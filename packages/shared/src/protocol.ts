import type { IceServerConfig } from './config.js';

export interface RoomParticipant {
  id: string;
  name: string;
  isSharing: boolean;
  isOwner?: boolean;
}

export interface BannedParticipant {
  banId: string;
  name: string;
}

export type PeerRole = 'broadcaster' | 'viewer';

/**
 * Structural equivalent of DOM RTCSessionDescriptionInit so both Node.js
 * signaling server and browser clients can share the exact type.
 */
export interface SessionDescriptionPayload {
  type: 'offer' | 'answer' | 'pranswer' | 'rollback';
  sdp?: string;
}

/**
 * Structural equivalent of DOM RTCIceCandidateInit.
 */
export interface IceCandidatePayload {
  candidate?: string;
  sdpMid?: string | null;
  sdpMLineIndex?: number | null;
  usernameFragment?: string | null;
}

// --- Client -> Server & Bidirectional Event Payloads (SRS Section 5.2) ---

export interface JoinRoomPayload {
  roomId: string;
  userName: string;
  clientToken?: string;
}

export interface RoomStatePayload {
  roomId: string;
  selfId?: string;
  ownerId?: string | null;
  users: RoomParticipant[];
  bannedUsers?: BannedParticipant[];
  iceServers?: IceServerConfig[];
}

export interface ShareStatusPayload {
  userId: string;
  isSharing: boolean;
}

export interface WatchRequestPayload {
  targetBroadcasterId: string;
  viewerId: string;
}

export interface StopWatchingPayload {
  targetBroadcasterId: string;
  viewerId: string;
}

export interface ViewerConstraintsPayload {
  targetBroadcasterId: string;
  viewerId: string;
  visible: boolean;
  maxWidth?: number;
  maxHeight?: number;
}

export interface WebRtcOfferPayload {
  targetId: string;
  senderId: string;
  sdp: SessionDescriptionPayload;
}

export interface WebRtcAnswerPayload {
  targetId: string;
  senderId: string;
  sdp: SessionDescriptionPayload;
}

export interface IceCandidateMessagePayload {
  targetId: string;
  senderId: string;
  candidate: IceCandidatePayload;
  /**
   * Optional role of the sender ('broadcaster' or 'viewer') so peers who are
   * simultaneously broadcasting to and viewing each other can disambuate
   * which RTCPeerConnection should receive the candidate.
   */
  senderRole?: PeerRole;
}

export interface KickUserPayload {
  targetUserId: string;
}

export interface BanUserPayload {
  targetUserId: string;
}

export interface UnbanUserPayload {
  banId: string;
}

export interface RoomModeratedPayload {
  roomId: string;
  action: 'kicked' | 'banned';
  message: string;
}

export interface ErrorPayload {
  code: string;
  message: string;
}

// --- Wire Envelope ---

export interface SignalingEnvelope<TType extends string, TPayload> {
  type: TType;
  payload: TPayload;
}

export type JoinRoomMessage = SignalingEnvelope<'join-room', JoinRoomPayload>;
export type RoomStateMessage = SignalingEnvelope<'room-state', RoomStatePayload>;
export type ShareStatusMessage = SignalingEnvelope<'share-status', ShareStatusPayload>;
export type WatchRequestMessage = SignalingEnvelope<'watch-request', WatchRequestPayload>;
export type StopWatchingMessage = SignalingEnvelope<'stop-watching', StopWatchingPayload>;
export type ViewerConstraintsMessage = SignalingEnvelope<
  'viewer-constraints',
  ViewerConstraintsPayload
>;
export type WebRtcOfferMessage = SignalingEnvelope<'webrtc-offer', WebRtcOfferPayload>;
export type WebRtcAnswerMessage = SignalingEnvelope<'webrtc-answer', WebRtcAnswerPayload>;
export type IceCandidateMessage = SignalingEnvelope<'ice-candidate', IceCandidateMessagePayload>;
export type KickUserMessage = SignalingEnvelope<'kick-user', KickUserPayload>;
export type BanUserMessage = SignalingEnvelope<'ban-user', BanUserPayload>;
export type UnbanUserMessage = SignalingEnvelope<'unban-user', UnbanUserPayload>;
export type RoomModeratedMessage = SignalingEnvelope<'room-moderated', RoomModeratedPayload>;
export type ErrorMessage = SignalingEnvelope<'error', ErrorPayload>;

export type ClientToServerMessage =
  | JoinRoomMessage
  | ShareStatusMessage
  | WatchRequestMessage
  | StopWatchingMessage
  | ViewerConstraintsMessage
  | WebRtcOfferMessage
  | WebRtcAnswerMessage
  | IceCandidateMessage
  | KickUserMessage
  | BanUserMessage
  | UnbanUserMessage;

export type ServerToClientMessage =
  | RoomStateMessage
  | ShareStatusMessage
  | WatchRequestMessage
  | StopWatchingMessage
  | ViewerConstraintsMessage
  | WebRtcOfferMessage
  | WebRtcAnswerMessage
  | IceCandidateMessage
  | RoomModeratedMessage
  | ErrorMessage;

export type SignalingMessage = ClientToServerMessage | ServerToClientMessage;

export const SIGNALING_EVENT_TYPES = [
  'join-room',
  'room-state',
  'share-status',
  'watch-request',
  'stop-watching',
  'viewer-constraints',
  'webrtc-offer',
  'webrtc-answer',
  'ice-candidate',
  'kick-user',
  'ban-user',
  'unban-user',
  'room-moderated',
  'error',
] as const;

export type SignalingEventType = (typeof SIGNALING_EVENT_TYPES)[number];

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value.trim().length > 0;
}

export function serializeMessage(message: SignalingMessage): string {
  return JSON.stringify(message);
}

/**
 * Parses and validates an incoming JSON signaling frame from a client.
 * Returns null if malformed or missing required fields.
 */
export function parseClientMessage(raw: string): ClientToServerMessage | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }

  if (!isRecord(parsed) || typeof parsed.type !== 'string' || !isRecord(parsed.payload)) {
    return null;
  }

  const { type, payload } = parsed;

  switch (type) {
    case 'join-room': {
      if (!isNonEmptyString(payload.roomId) || !isNonEmptyString(payload.userName)) {
        return null;
      }
      const clientToken = isNonEmptyString(payload.clientToken)
        ? payload.clientToken.trim().slice(0, 128)
        : undefined;
      return {
        type: 'join-room',
        payload: {
          roomId: payload.roomId.trim(),
          userName: payload.userName.trim(),
          ...(clientToken ? { clientToken } : {}),
        },
      };
    }

    case 'share-status':
      if (typeof payload.isSharing !== 'boolean') {
        return null;
      }
      return {
        type: 'share-status',
        payload: {
          userId: typeof payload.userId === 'string' ? payload.userId : '',
          isSharing: payload.isSharing,
        },
      };

    case 'watch-request':
      if (!isNonEmptyString(payload.targetBroadcasterId)) {
        return null;
      }
      return {
        type: 'watch-request',
        payload: {
          targetBroadcasterId: payload.targetBroadcasterId,
          viewerId: typeof payload.viewerId === 'string' ? payload.viewerId : '',
        },
      };

    case 'stop-watching':
      if (!isNonEmptyString(payload.targetBroadcasterId)) {
        return null;
      }
      return {
        type: 'stop-watching',
        payload: {
          targetBroadcasterId: payload.targetBroadcasterId,
          viewerId: typeof payload.viewerId === 'string' ? payload.viewerId : '',
        },
      };

    case 'viewer-constraints': {
      if (!isNonEmptyString(payload.targetBroadcasterId) || typeof payload.visible !== 'boolean') {
        return null;
      }
      const clampDim = (val: unknown, max: number): number | undefined => {
        if (val === undefined || val === null) return undefined;
        if (typeof val !== 'number' || !Number.isFinite(val) || val <= 0) return undefined;
        return Math.min(max, Math.max(64, Math.round(val)));
      };
      const maxWidth = clampDim(payload.maxWidth, 7680);
      const maxHeight = clampDim(payload.maxHeight, 4320);
      return {
        type: 'viewer-constraints',
        payload: {
          targetBroadcasterId: payload.targetBroadcasterId,
          viewerId: typeof payload.viewerId === 'string' ? payload.viewerId : '',
          visible: payload.visible,
          ...(maxWidth !== undefined ? { maxWidth } : {}),
          ...(maxHeight !== undefined ? { maxHeight } : {}),
        },
      };
    }

    case 'webrtc-offer':
      if (
        !isNonEmptyString(payload.targetId) ||
        !isRecord(payload.sdp) ||
        payload.sdp.type !== 'offer' ||
        typeof payload.sdp.sdp !== 'string'
      ) {
        return null;
      }
      return {
        type: 'webrtc-offer',
        payload: {
          targetId: payload.targetId,
          senderId: typeof payload.senderId === 'string' ? payload.senderId : '',
          sdp: {
            type: 'offer',
            sdp: payload.sdp.sdp,
          },
        },
      };

    case 'webrtc-answer':
      if (
        !isNonEmptyString(payload.targetId) ||
        !isRecord(payload.sdp) ||
        payload.sdp.type !== 'answer' ||
        typeof payload.sdp.sdp !== 'string'
      ) {
        return null;
      }
      return {
        type: 'webrtc-answer',
        payload: {
          targetId: payload.targetId,
          senderId: typeof payload.senderId === 'string' ? payload.senderId : '',
          sdp: {
            type: 'answer',
            sdp: payload.sdp.sdp,
          },
        },
      };

    case 'ice-candidate': {
      if (!isNonEmptyString(payload.targetId) || !isRecord(payload.candidate)) {
        return null;
      }
      const senderRole =
        payload.senderRole === 'broadcaster' || payload.senderRole === 'viewer'
          ? payload.senderRole
          : undefined;
      return {
        type: 'ice-candidate',
        payload: {
          targetId: payload.targetId,
          senderId: typeof payload.senderId === 'string' ? payload.senderId : '',
          candidate: payload.candidate as IceCandidatePayload,
          ...(senderRole ? { senderRole } : {}),
        },
      };
    }

    case 'kick-user':
      if (!isNonEmptyString(payload.targetUserId)) {
        return null;
      }
      return {
        type: 'kick-user',
        payload: {
          targetUserId: payload.targetUserId.trim(),
        },
      };

    case 'ban-user':
      if (!isNonEmptyString(payload.targetUserId)) {
        return null;
      }
      return {
        type: 'ban-user',
        payload: {
          targetUserId: payload.targetUserId.trim(),
        },
      };

    case 'unban-user':
      if (!isNonEmptyString(payload.banId)) {
        return null;
      }
      return {
        type: 'unban-user',
        payload: {
          banId: payload.banId.trim(),
        },
      };

    default:
      return null;
  }
}

/**
 * Parses an incoming JSON signaling frame received by a client from the server.
 */
export function parseServerMessage(raw: string): ServerToClientMessage | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }

  if (!isRecord(parsed) || typeof parsed.type !== 'string' || !isRecord(parsed.payload)) {
    return null;
  }

  const { type, payload } = parsed;

  if (type === 'room-state') {
    if (!Array.isArray(payload.users) || typeof payload.roomId !== 'string') {
      return null;
    }
    return parsed as unknown as RoomStateMessage;
  }

  if (type === 'room-moderated') {
    if (
      typeof payload.roomId !== 'string' ||
      (payload.action !== 'kicked' && payload.action !== 'banned') ||
      typeof payload.message !== 'string'
    ) {
      return null;
    }
    return parsed as unknown as RoomModeratedMessage;
  }

  if (type === 'error') {
    if (typeof payload.code !== 'string' || typeof payload.message !== 'string') {
      return null;
    }
    return parsed as unknown as ErrorMessage;
  }

  if (type === 'viewer-constraints') {
    const isValidOptionalDim = (val: unknown): boolean =>
      val === undefined || (typeof val === 'number' && Number.isFinite(val) && val > 0);
    if (
      typeof payload.targetBroadcasterId !== 'string' ||
      typeof payload.viewerId !== 'string' ||
      typeof payload.visible !== 'boolean' ||
      !isValidOptionalDim(payload.maxWidth) ||
      !isValidOptionalDim(payload.maxHeight)
    ) {
      return null;
    }
    return parsed as unknown as ViewerConstraintsMessage;
  }

  if (
    type === 'share-status' ||
    type === 'watch-request' ||
    type === 'stop-watching' ||
    type === 'webrtc-offer' ||
    type === 'webrtc-answer' ||
    type === 'ice-candidate'
  ) {
    return parsed as unknown as ServerToClientMessage;
  }

  return null;
}
