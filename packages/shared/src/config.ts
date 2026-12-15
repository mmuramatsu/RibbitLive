export interface IceServerConfig {
  urls: string | string[];
  username?: string;
  credential?: string;
}

/**
 * Default ICE servers per SRS Section 5.1 (Google public STUN).
 * Optional TURN servers (e.g., self-hosted coturn) can be appended via env config.
 */
export const DEFAULT_ICE_SERVERS: readonly IceServerConfig[] = [
  { urls: 'stun:stun.l.google.com:19302' },
  { urls: 'stun:stun1.l.google.com:19302' },
];

export interface CapturePreset {
  id: '1080p30' | '1080p60';
  label: string;
  width: number;
  height: number;
  frameRate: number;
  contentHint: 'detail' | 'motion';
}

/**
 * Capture constraints per SRS NFR-1.2:
 * Default 1920x1080 @ 30fps, configurable up to 60fps for high-motion content.
 */
export const CAPTURE_PRESETS: Record<CapturePreset['id'], CapturePreset> = {
  '1080p30': {
    id: '1080p30',
    label: '1080p · 30 fps (Sharp / Default)',
    width: 1920,
    height: 1080,
    frameRate: 30,
    contentHint: 'detail',
  },
  '1080p60': {
    id: '1080p60',
    label: '1080p · 60 fps (High Motion)',
    width: 1920,
    height: 1080,
    frameRate: 60,
    contentHint: 'motion',
  },
};

export const ROOM_LIMITS = {
  maxRoomIdLength: 64,
  maxUserNameLength: 40,
  recommendedMaxViewersPerBroadcaster: 4,
} as const;

export function sanitizeRoomId(input: string): string {
  return input
    .trim()
    .replace(/[^a-zA-Z0-9_-]/g, '-')
    .replace(/-+/g, '-')
    .replace(/^-|-$/g, '')
    .slice(0, ROOM_LIMITS.maxRoomIdLength);
}

export function sanitizeUserName(input: string): string {
  return input.trim().slice(0, ROOM_LIMITS.maxUserNameLength);
}
