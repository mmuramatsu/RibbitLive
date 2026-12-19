export const DESKTOP_WINDOWS_DOWNLOAD_PATH = '/download/windows';

export interface DesktopReleaseMetadata {
  version: string | null;
  downloadUrl: string;
  available: boolean;
}

let cachedMetadataPromise: Promise<DesktopReleaseMetadata | null> | null = null;

/**
 * Fetches cached metadata about the latest Windows desktop installer from the server.
 * Cached for the lifetime of the page session; fails silently so the direct download
 * link remains usable even if metadata lookup fails.
 */
export function fetchDesktopReleaseMetadata(): Promise<DesktopReleaseMetadata | null> {
  if (!cachedMetadataPromise) {
    cachedMetadataPromise = (async () => {
      try {
        const response = await fetch('/api/desktop-release', {
          headers: { Accept: 'application/json' },
        });
        if (!response.ok) {
          return null;
        }
        const data = (await response.json()) as Partial<DesktopReleaseMetadata>;
        const version =
          typeof data.version === 'string' && data.version.trim().length > 0
            ? data.version.trim()
            : null;
        const downloadUrl =
          typeof data.downloadUrl === 'string' && data.downloadUrl.startsWith('/')
            ? data.downloadUrl
            : DESKTOP_WINDOWS_DOWNLOAD_PATH;
        return {
          version,
          downloadUrl,
          available: Boolean(data.available),
        };
      } catch {
        return null;
      }
    })();
  }
  return cachedMetadataPromise;
}
