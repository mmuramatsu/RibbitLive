import { createHmac } from 'node:crypto';
import { DEFAULT_ICE_SERVERS, type IceServerConfig } from '@ribbitlive/shared';

export type TurnAuthMode = 'hmac' | 'static' | 'none';

export interface IceServerProvider {
  readonly turnEnabled: boolean;
  readonly turnMode: TurnAuthMode;
  readonly turnUrls: readonly string[];
  getIceServers(clientId: string, nowSeconds?: number): IceServerConfig[];
}

function splitUrlList(raw: string | undefined): string[] {
  if (!raw) return [];
  return raw
    .split(',')
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);
}

/**
 * Generates short-lived coturn REST API (`use-auth-secret`) HMAC-SHA1 credentials
 * per draft-uberti-behave-turn-rest so the shared TURN secret never leaves the server.
 */
export function generateTurnRestCredentials(
  secret: string,
  clientId: string,
  ttlSeconds: number,
  nowSeconds: number = Math.floor(Date.now() / 1000),
): { username: string; credential: string } {
  const expiry = nowSeconds + ttlSeconds;
  const safeId = clientId.replace(/[^a-zA-Z0-9_-]/g, '').slice(0, 32) || 'peer';
  const username = `${expiry}:${safeId}`;
  const credential = createHmac('sha1', secret).update(username).digest('base64');
  return { username, credential };
}

/**
 * Builds an ICE server provider from environment variables:
 * - Dynamic coturn HMAC (recommended): `TURN_HOST` (or `TURN_URLS`) + `TURN_SECRET` (+ optional `TURN_PORT`, `TURNS_PORT`, `TURN_TTL_SECONDS`)
 * - Static TURN credentials (optional): `TURN_URLS` (or `TURN_HOST`) + `TURN_USERNAME` + `TURN_CREDENTIAL`
 * - STUN overrides (optional): `STUN_URLS` (comma-separated); defaults to `DEFAULT_ICE_SERVERS`
 */
export function createIceServerProvider(
  env: Readonly<Record<string, string | undefined>> = process.env,
): IceServerProvider {
  const customStunUrls = splitUrlList(env.STUN_URLS);
  const stunServers: IceServerConfig[] =
    customStunUrls.length > 0
      ? customStunUrls.map((urls) => ({ urls }))
      : DEFAULT_ICE_SERVERS.map((s) => ({
          urls: s.urls,
          ...(s.username ? { username: s.username } : {}),
          ...(s.credential ? { credential: s.credential } : {}),
        }));

  const turnHost = env.TURN_HOST?.trim() || '';
  const turnPort = Number(env.TURN_PORT) || 3478;
  const turnsPort = env.TURNS_PORT ? Number(env.TURNS_PORT) : null;

  let turnUrls = splitUrlList(env.TURN_URLS);
  if (turnUrls.length === 0 && turnHost) {
    turnUrls = [
      `turn:${turnHost}:${turnPort}?transport=udp`,
      `turn:${turnHost}:${turnPort}?transport=tcp`,
    ];
    if (turnsPort && Number.isFinite(turnsPort) && turnsPort > 0) {
      turnUrls.push(`turns:${turnHost}:${turnsPort}?transport=tcp`);
    }
    // Also expose the coturn host as a low-latency STUN server.
    stunServers.unshift({ urls: `stun:${turnHost}:${turnPort}` });
  }

  const turnSecret = env.TURN_SECRET?.trim() || '';
  const turnUsername = env.TURN_USERNAME?.trim() || '';
  const turnCredential = env.TURN_CREDENTIAL?.trim() || '';
  const parsedTtl = Number(env.TURN_TTL_SECONDS);
  const ttlSeconds = Number.isFinite(parsedTtl) && parsedTtl >= 300 ? Math.floor(parsedTtl) : 43_200;

  if (turnUrls.length > 0 && turnSecret) {
    return {
      turnEnabled: true,
      turnMode: 'hmac',
      turnUrls,
      getIceServers(clientId: string, nowSeconds?: number): IceServerConfig[] {
        const { username, credential } = generateTurnRestCredentials(
          turnSecret,
          clientId,
          ttlSeconds,
          nowSeconds,
        );
        return [
          ...stunServers,
          {
            urls: [...turnUrls],
            username,
            credential,
          },
        ];
      },
    };
  }

  if (turnUrls.length > 0 && turnUsername && turnCredential) {
    return {
      turnEnabled: true,
      turnMode: 'static',
      turnUrls,
      getIceServers(): IceServerConfig[] {
        return [
          ...stunServers,
          {
            urls: [...turnUrls],
            username: turnUsername,
            credential: turnCredential,
          },
        ];
      },
    };
  }

  return {
    turnEnabled: false,
    turnMode: 'none',
    turnUrls: [],
    getIceServers(): IceServerConfig[] {
      return stunServers.map((s) => ({ ...s }));
    },
  };
}
