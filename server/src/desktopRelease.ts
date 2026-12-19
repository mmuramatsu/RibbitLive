import type { IncomingMessage, ServerResponse } from 'node:http';

export const DEFAULT_DESKTOP_RELEASE_MANIFEST_URL =
  'https://github.com/mmuramatsu/RibbitLive/releases/latest/download/latest.json';
export const DEFAULT_DESKTOP_RELEASE_FALLBACK_URL =
  'https://github.com/mmuramatsu/RibbitLive/releases/latest';
export const DEFAULT_DESKTOP_RELEASE_CACHE_TTL_MS = 10 * 60 * 1000;
const FAILURE_CACHE_TTL_MS = 30 * 1000;
const DEFAULT_FETCH_TIMEOUT_MS = 5_000;

interface TauriPlatformEntry {
  url?: unknown;
  signature?: unknown;
}

interface TauriReleaseManifest {
  version?: unknown;
  notes?: unknown;
  pub_date?: unknown;
  platforms?: Record<string, TauriPlatformEntry | undefined>;
}

export interface DesktopReleaseInfo {
  /** Resolved version string without a leading "v" (e.g. "0.1.1"), or null when unavailable. */
  version: string | null;
  /** Direct installer URL if resolved, otherwise the GitHub Releases fallback URL. */
  redirectUrl: string;
  /** True when a direct installer URL was resolved from the manifest; false when using fallback. */
  resolved: boolean;
}

export interface DesktopReleaseResolver {
  readonly manifestUrl: string;
  readonly fallbackUrl: string;
  readonly cacheTtlMs: number;
  resolveWindowsDownload(): Promise<DesktopReleaseInfo>;
}

export interface CreateDesktopReleaseResolverOptions {
  manifestUrl?: string;
  fallbackUrl?: string;
  cacheTtlMs?: number;
  failureCacheTtlMs?: number;
  fetchTimeoutMs?: number;
  fetchImpl?: typeof fetch;
  now?: () => number;
}

function isAllowedUrl(candidate: unknown, allowHttp: boolean): candidate is string {
  if (typeof candidate !== 'string') return false;
  const trimmed = candidate.trim();
  if (!trimmed) return false;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === 'https:') return true;
    if (allowHttp && parsed.protocol === 'http:') return true;
    return false;
  } catch {
    return false;
  }
}

function normalizeUrl(raw: string): string {
  return new URL(raw.trim()).toString();
}

function urlEndsWith(rawUrl: string, suffix: string): boolean {
  try {
    return new URL(rawUrl).pathname.toLowerCase().endsWith(suffix.toLowerCase());
  } catch {
    return false;
  }
}

function normalizeVersion(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const cleaned = raw.trim().replace(/^v/i, '');
  return cleaned.length > 0 ? cleaned : null;
}

/**
 * Extracts the best Windows installer URL from a Tauri v2 `latest.json` updater manifest.
 * Prefers the NSIS `.exe` installer over `.msi` so web users get a single-click setup `.exe`.
 */
export function extractWindowsInstallerUrl(
  manifest: unknown,
  allowHttp = false,
): { url: string; version: string | null } | null {
  if (!manifest || typeof manifest !== 'object') {
    return null;
  }

  const parsed = manifest as TauriReleaseManifest;
  const platforms = parsed.platforms;
  if (!platforms || typeof platforms !== 'object') {
    return null;
  }

  const version = normalizeVersion(parsed.version);

  const validUrl = (entry: TauriPlatformEntry | undefined): string | null => {
    if (!entry || !isAllowedUrl(entry.url, allowHttp)) {
      return null;
    }
    return normalizeUrl(entry.url);
  };

  const windowsEntries: Array<[string, string]> = [];
  for (const [key, entry] of Object.entries(platforms)) {
    if (!key.toLowerCase().startsWith('windows')) continue;
    const url = validUrl(entry);
    if (url) {
      windowsEntries.push([key.toLowerCase(), url]);
    }
  }

  if (windowsEntries.length === 0) {
    return null;
  }

  const byKey = new Map(windowsEntries);

  // 1. Explicit x64 NSIS .exe
  const nsisUrl = byKey.get('windows-x86_64-nsis');
  if (nsisUrl && urlEndsWith(nsisUrl, '.exe')) {
    return { url: nsisUrl, version };
  }

  // 2. Default x64 target if it points to an .exe
  const defaultWinUrl = byKey.get('windows-x86_64');
  if (defaultWinUrl && urlEndsWith(defaultWinUrl, '.exe')) {
    return { url: defaultWinUrl, version };
  }

  // 3. Any Windows target pointing to an .exe
  const anyExe = windowsEntries.find(([, url]) => urlEndsWith(url, '.exe'));
  if (anyExe) {
    return { url: anyExe[1], version };
  }

  // 4. Fallback to x64 MSI or any Windows MSI
  const msiUrl = byKey.get('windows-x86_64-msi');
  if (msiUrl && urlEndsWith(msiUrl, '.msi')) {
    return { url: msiUrl, version };
  }
  if (defaultWinUrl && urlEndsWith(defaultWinUrl, '.msi')) {
    return { url: defaultWinUrl, version };
  }
  const anyMsi = windowsEntries.find(([, url]) => urlEndsWith(url, '.msi'));
  if (anyMsi) {
    return { url: anyMsi[1], version };
  }

  // 5. Last resort: any valid Windows platform URL in the manifest
  return { url: nsisUrl ?? defaultWinUrl ?? windowsEntries[0]![1], version };
}

/**
 * Creates a cached resolver that reads Tauri's `latest.json` from GitHub Releases
 * and returns the direct Windows `.exe` installer URL for `/download/windows` redirects.
 */
export function createDesktopReleaseResolver(
  env: Readonly<Record<string, string | undefined>> = process.env,
  options: CreateDesktopReleaseResolverOptions = {},
): DesktopReleaseResolver {
  const manifestUrl =
    options.manifestUrl?.trim() ||
    env.DESKTOP_RELEASE_MANIFEST_URL?.trim() ||
    DEFAULT_DESKTOP_RELEASE_MANIFEST_URL;

  const fallbackUrl =
    options.fallbackUrl?.trim() ||
    env.DESKTOP_RELEASE_FALLBACK_URL?.trim() ||
    DEFAULT_DESKTOP_RELEASE_FALLBACK_URL;

  const envTtl = Number(env.DESKTOP_RELEASE_CACHE_TTL_MS);
  const cacheTtlMs =
    options.cacheTtlMs ??
    (Number.isFinite(envTtl) && envTtl >= 10_000 ? Math.floor(envTtl) : DEFAULT_DESKTOP_RELEASE_CACHE_TTL_MS);

  const failureCacheTtlMs = options.failureCacheTtlMs ?? FAILURE_CACHE_TTL_MS;
  const fetchTimeoutMs = options.fetchTimeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS;
  const fetchImpl = options.fetchImpl ?? fetch;
  const now = options.now ?? (() => Date.now());

  let allowHttp = false;
  try {
    allowHttp = new URL(manifestUrl).protocol === 'http:';
  } catch {
    allowHttp = false;
  }

  let cache: { value: DesktopReleaseInfo; expiresAt: number } | null = null;
  let inFlight: Promise<DesktopReleaseInfo> | null = null;

  const fetchLatest = async (): Promise<DesktopReleaseInfo> => {
    try {
      const response = await fetchImpl(manifestUrl, {
        method: 'GET',
        headers: {
          Accept: 'application/json',
          'User-Agent': 'RibbitLive-Server',
        },
        redirect: 'follow',
        signal: AbortSignal.timeout(fetchTimeoutMs),
      });

      if (!response.ok) {
        throw new Error(`HTTP ${response.status}`);
      }

      const json: unknown = await response.json();
      const extracted = extractWindowsInstallerUrl(json, allowHttp);
      if (!extracted) {
        throw new Error('No Windows installer URL found in release manifest');
      }

      const resolved: DesktopReleaseInfo = {
        version: extracted.version,
        redirectUrl: extracted.url,
        resolved: true,
      };
      cache = { value: resolved, expiresAt: now() + cacheTtlMs };
      return resolved;
    } catch (err) {
      console.warn(
        `[Ribbit Live] Failed to resolve latest desktop release from ${manifestUrl}:`,
        err instanceof Error ? err.message : String(err),
      );
      const fallback: DesktopReleaseInfo = {
        version: null,
        redirectUrl: fallbackUrl,
        resolved: false,
      };
      cache = { value: fallback, expiresAt: now() + failureCacheTtlMs };
      return fallback;
    }
  };

  return {
    manifestUrl,
    fallbackUrl,
    cacheTtlMs,
    async resolveWindowsDownload(): Promise<DesktopReleaseInfo> {
      const currentTime = now();
      if (cache && currentTime < cache.expiresAt) {
        return cache.value;
      }

      if (!inFlight) {
        inFlight = fetchLatest().finally(() => {
          inFlight = null;
        });
      }

      return inFlight;
    },
  };
}

/**
 * Handles desktop download redirect (`/download/windows`) and release metadata
 * (`/api/desktop-release`) routes. Returns `true` when the request was handled.
 */
export async function handleDesktopReleaseRequest(
  req: IncomingMessage,
  res: ServerResponse,
  pathname: string,
  resolver: DesktopReleaseResolver,
): Promise<boolean> {
  if (req.method !== 'GET' && req.method !== 'HEAD') {
    return false;
  }

  const normalizedPath =
    pathname.length > 1 && pathname.endsWith('/') ? pathname.slice(0, -1) : pathname;

  if (normalizedPath === '/download/windows') {
    const release = await resolver.resolveWindowsDownload();
    res.writeHead(302, {
      Location: release.redirectUrl,
      'Cache-Control': 'no-store',
    });
    res.end();
    return true;
  }

  if (normalizedPath === '/api/desktop-release') {
    const release = await resolver.resolveWindowsDownload();
    res.writeHead(200, {
      'Content-Type': 'application/json; charset=utf-8',
      'Cache-Control': 'public, max-age=60',
    });
    if (req.method === 'HEAD') {
      res.end();
    } else {
      res.end(
        JSON.stringify({
          version: release.version,
          downloadUrl: '/download/windows',
          available: release.resolved,
        }),
      );
    }
    return true;
  }

  return false;
}
