import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  BannedParticipant,
  CapturePreset,
  RoomParticipant,
  ServerToClientMessage,
} from '@ribbitlive/shared';
import { getActiveMessages } from '../i18n/LanguageContext';
import type { DesktopAudioChoice } from '../services/nativeAudio';
import {
  isNativeBroadcasterSupported,
  type NativeBroadcastStats,
  type NativeQualityOptions,
} from '../services/nativeBroadcaster';
import {
  resolveClientToken,
  SignalingClient,
  type ConnectionState,
} from '../services/signalingClient';
import {
  WebRTCManager,
  type CaptureSurface,
  type NativeShareRequest,
  type StreamStats,
} from '../services/webrtcManager';

export interface RoomSessionState {
  connectionState: ConnectionState;
  hasJoined: boolean;
  roomId: string;
  selfId: string;
  ownerId: string | null;
  isOwner: boolean;
  participants: RoomParticipant[];
  bannedUsers: BannedParticipant[];
  nativeBroadcasterAvailable: boolean;
  isSharing: boolean;
  isNativeBroadcasting: boolean;
  activeSourceId: string | null;
  activeSourceTitle: string | null;
  hasLocalAudio: boolean;
  localAudioLabel: string | null;
  captureSurface: CaptureSurface | null;
  activeViewerCount: number;
  broadcastStats: NativeBroadcastStats | null;
  watchingBroadcasterId: string | null;
  remoteStream: MediaStream | null;
  hasRemoteAudio: boolean;
  streamStats: StreamStats | null;
  errorMessage: string | null;
}

export interface RoomSessionActions {
  startSharing: (presetId: CapturePreset['id'], audioChoice?: DesktopAudioChoice) => Promise<void>;
  startNativeSharing: (request: NativeShareRequest) => Promise<boolean>;
  changeSource: (presetId: CapturePreset['id'], audioChoice?: DesktopAudioChoice) => Promise<void>;
  changeNativeSource: (request: NativeShareRequest) => Promise<boolean>;
  updateNativeQuality: (options: NativeQualityOptions) => Promise<void>;
  switchDesktopAudioSource: (audioChoice: DesktopAudioChoice) => Promise<boolean>;
  stopSharing: () => void;
  watchBroadcaster: (broadcasterId: string) => void;
  stopWatching: () => void;
  updateViewerConstraints: (visible: boolean, maxWidth?: number, maxHeight?: number) => void;
  kickUser: (targetUserId: string) => void;
  banUser: (targetUserId: string) => void;
  unbanUser: (banId: string) => void;
  dismissError: () => void;
}

export function useRoomSession(
  roomId: string,
  userName: string,
  onModerated?: (notice: string) => void,
  onJoined?: () => void,
): RoomSessionState & RoomSessionActions {
  const [connectionState, setConnectionState] = useState<ConnectionState>('connecting');
  const [hasJoined, setHasJoined] = useState(false);
  const [selfId, setSelfId] = useState('');
  const [ownerId, setOwnerId] = useState<string | null>(null);
  const [participants, setParticipants] = useState<RoomParticipant[]>([]);
  const [bannedUsers, setBannedUsers] = useState<BannedParticipant[]>([]);
  const [nativeBroadcasterAvailable, setNativeBroadcasterAvailable] = useState(false);
  const [isSharing, setIsSharing] = useState(false);
  const [isNativeBroadcasting, setIsNativeBroadcasting] = useState(false);
  const [activeSourceId, setActiveSourceId] = useState<string | null>(null);
  const [activeSourceTitle, setActiveSourceTitle] = useState<string | null>(null);
  const [hasLocalAudio, setHasLocalAudio] = useState(false);
  const [localAudioLabel, setLocalAudioLabel] = useState<string | null>(null);
  const [captureSurface, setCaptureSurface] = useState<CaptureSurface | null>(null);
  const [activeViewerCount, setActiveViewerCount] = useState(0);
  const [broadcastStats, setBroadcastStats] = useState<NativeBroadcastStats | null>(null);
  const [watchingBroadcasterId, setWatchingBroadcasterId] = useState<string | null>(null);
  const [remoteStream, setRemoteStream] = useState<MediaStream | null>(null);
  const [hasRemoteAudio, setHasRemoteAudio] = useState(false);
  const [streamStats, setStreamStats] = useState<StreamStats | null>(null);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  const signalingRef = useRef<SignalingClient | null>(null);
  const webrtcRef = useRef<WebRTCManager | null>(null);
  const hasJoinedRef = useRef(false);
  const handledTerminalExitRef = useRef(false);
  const onModeratedRef = useRef(onModerated);
  const onJoinedRef = useRef(onJoined);
  onModeratedRef.current = onModerated;
  onJoinedRef.current = onJoined;

  useEffect(() => {
    let active = true;
    void isNativeBroadcasterSupported().then((supported) => {
      if (active) {
        setNativeBroadcasterAvailable(supported);
      }
    });
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    hasJoinedRef.current = false;
    handledTerminalExitRef.current = false;
    setHasJoined(false);

    const failBeforeJoin = (notice: string) => {
      if (cancelled || handledTerminalExitRef.current) return;
      handledTerminalExitRef.current = true;
      webrtcRef.current?.destroy();
      signalingRef.current?.disconnect();
      onModeratedRef.current?.(notice);
    };

    const signaling = new SignalingClient({
      onStateChange: (state) => {
        setConnectionState(state);
        if (state === 'error') {
          const msg = getActiveMessages().errors.signalingConnection;
          if (!hasJoinedRef.current) {
            failBeforeJoin(msg);
          } else {
            setErrorMessage(msg);
          }
        }
      },
      onOpen: () => {
        setErrorMessage(null);
        void resolveClientToken().then((clientToken) => {
          if (cancelled) return;
          signaling.send({
            type: 'join-room',
            payload: { roomId, userName, clientToken },
          });
        });
      },
      onMessage: (message: ServerToClientMessage) => {
        const webrtc = webrtcRef.current;
        if (!webrtc) return;

        switch (message.type) {
          case 'room-state': {
            if (message.payload.iceServers && message.payload.iceServers.length > 0) {
              webrtc.setIceServers(message.payload.iceServers);
            }
            if (!hasJoinedRef.current) {
              hasJoinedRef.current = true;
              setHasJoined(true);
              onJoinedRef.current?.();
            }
            if (message.payload.selfId) {
              setSelfId(message.payload.selfId);
              webrtc.setSelfId(message.payload.selfId);
            }
            if (message.payload.ownerId !== undefined) {
              setOwnerId(message.payload.ownerId ?? null);
            } else {
              const foundOwner = message.payload.users.find((u) => u.isOwner);
              setOwnerId(foundOwner?.id ?? null);
            }
            setParticipants(message.payload.users);
            setBannedUsers(message.payload.bannedUsers ?? []);

            // If the broadcaster we're watching left or stopped sharing, tear down cleanly.
            const currentBroadcasterId = webrtc.getWatchingBroadcasterId();
            if (currentBroadcasterId) {
              const broadcaster = message.payload.users.find(
                (u) => u.id === currentBroadcasterId,
              );
              if (!broadcaster || !broadcaster.isSharing) {
                webrtc.handleBroadcasterStopped(currentBroadcasterId);
              }
            }
            break;
          }

          case 'share-status': {
            const { userId, isSharing: nextSharing } = message.payload;
            setParticipants((prev) =>
              prev.map((p) => (p.id === userId ? { ...p, isSharing: nextSharing } : p)),
            );
            if (!nextSharing) {
              webrtc.handleBroadcasterStopped(userId);
            }
            break;
          }

          case 'watch-request': {
            void webrtc.handleWatchRequest(message.payload.viewerId);
            break;
          }

          case 'stop-watching': {
            webrtc.handleStopWatching(message.payload.viewerId);
            break;
          }

          case 'viewer-constraints': {
            void webrtc.handleViewerConstraints(
              message.payload.viewerId,
              message.payload.visible,
              message.payload.maxWidth,
              message.payload.maxHeight,
            );
            break;
          }

          case 'webrtc-offer': {
            void webrtc.handleOffer(message.payload.senderId, message.payload.sdp);
            break;
          }

          case 'webrtc-answer': {
            void webrtc.handleAnswer(message.payload.senderId, message.payload.sdp);
            break;
          }

          case 'ice-candidate': {
            void webrtc.handleIceCandidate(
              message.payload.senderId,
              message.payload.candidate,
              message.payload.senderRole,
            );
            break;
          }

          case 'room-moderated': {
            handledTerminalExitRef.current = true;
            webrtc.destroy();
            signaling.disconnect();
            const msgs = getActiveMessages();
            const notice =
              message.payload.action === 'kicked'
                ? msgs.moderation.kickedNotice(message.payload.roomId)
                : msgs.moderation.bannedNotice(message.payload.roomId);
            onModeratedRef.current?.(notice);
            break;
          }

          case 'error': {
            const serverCodes = getActiveMessages().errors.serverCodes;
            const localized =
              message.payload.code in serverCodes
                ? serverCodes[message.payload.code as keyof typeof serverCodes]
                : message.payload.message;
            if (!hasJoinedRef.current) {
              failBeforeJoin(localized);
            } else {
              setErrorMessage(localized);
            }
            break;
          }
        }
      },
      onClose: () => {
        if (!hasJoinedRef.current && !cancelled && !handledTerminalExitRef.current) {
          failBeforeJoin(getActiveMessages().errors.closedBeforeJoin);
          return;
        }
        webrtcRef.current?.destroy();
        setIsSharing(false);
        setIsNativeBroadcasting(false);
        setActiveSourceId(null);
        setActiveSourceTitle(null);
        setHasLocalAudio(false);
        setLocalAudioLabel(null);
        setCaptureSurface(null);
        setActiveViewerCount(0);
        setBroadcastStats(null);
        setWatchingBroadcasterId(null);
        setRemoteStream(null);
        setHasRemoteAudio(false);
        setStreamStats(null);
      },
    });

    const webrtc = new WebRTCManager({
      sendSignal: (msg) => {
        signaling.send(msg);
      },
      onSharingChange: (sharing, viewerCount, hasAudio, surface, audioLabel, meta) => {
        setIsSharing(sharing);
        setIsNativeBroadcasting(Boolean(meta?.isNative));
        setActiveSourceId(meta?.sourceId ?? null);
        setActiveSourceTitle(meta?.sourceTitle ?? null);
        setHasLocalAudio(hasAudio);
        setLocalAudioLabel(audioLabel);
        setCaptureSurface(surface);
        setActiveViewerCount(viewerCount);
      },
      onRemoteStreamChange: (broadcasterId, stream, hasAudio) => {
        setWatchingBroadcasterId(broadcasterId);
        setRemoteStream(stream);
        setHasRemoteAudio(hasAudio);
      },
      onStreamStatsChange: (stats) => {
        setStreamStats(stats);
      },
      onBroadcastStatsChange: (stats) => {
        setBroadcastStats(stats);
      },
      onError: (msg) => {
        setErrorMessage(msg);
      },
    });

    signalingRef.current = signaling;
    webrtcRef.current = webrtc;
    signaling.connect();

    const handleBeforeUnload = () => {
      webrtc.destroy();
      signaling.disconnect();
    };
    window.addEventListener('beforeunload', handleBeforeUnload);

    return () => {
      cancelled = true;
      window.removeEventListener('beforeunload', handleBeforeUnload);
      webrtc.destroy();
      signaling.disconnect();
      signalingRef.current = null;
      webrtcRef.current = null;
    };
  }, [roomId, userName]);

  const startSharing = useCallback(
    async (presetId: CapturePreset['id'], audioChoice: DesktopAudioChoice = { kind: 'auto' }) => {
      setErrorMessage(null);
      await webrtcRef.current?.startSharing(presetId, audioChoice);
    },
    [],
  );

  const startNativeSharing = useCallback(
    async (request: NativeShareRequest): Promise<boolean> => {
      setErrorMessage(null);
      return (await webrtcRef.current?.startNativeSharing(request)) ?? false;
    },
    [],
  );

  const changeSource = useCallback(
    async (presetId: CapturePreset['id'], audioChoice: DesktopAudioChoice = { kind: 'auto' }) => {
      setErrorMessage(null);
      await webrtcRef.current?.changeSource(presetId, audioChoice);
    },
    [],
  );

  const changeNativeSource = useCallback(
    async (request: NativeShareRequest): Promise<boolean> => {
      setErrorMessage(null);
      return (await webrtcRef.current?.changeNativeSource(request)) ?? false;
    },
    [],
  );

  const updateNativeQuality = useCallback(async (options: NativeQualityOptions) => {
    await webrtcRef.current?.updateNativeQuality(options);
  }, []);

  const switchDesktopAudioSource = useCallback(
    async (audioChoice: DesktopAudioChoice): Promise<boolean> => {
      setErrorMessage(null);
      return (await webrtcRef.current?.switchDesktopAudioSource(audioChoice)) ?? false;
    },
    [],
  );

  const stopSharing = useCallback(() => {
    webrtcRef.current?.stopSharing(true);
  }, []);

  const watchBroadcaster = useCallback((broadcasterId: string) => {
    setErrorMessage(null);
    webrtcRef.current?.watchBroadcaster(broadcasterId);
  }, []);

  const stopWatching = useCallback(() => {
    webrtcRef.current?.stopWatching(true);
  }, []);

  const updateViewerConstraints = useCallback(
    (visible: boolean, maxWidth?: number, maxHeight?: number) => {
      webrtcRef.current?.updateViewerConstraints(visible, maxWidth, maxHeight);
    },
    [],
  );

  const kickUser = useCallback((targetUserId: string) => {
    signalingRef.current?.send({
      type: 'kick-user',
      payload: { targetUserId },
    });
  }, []);

  const banUser = useCallback((targetUserId: string) => {
    signalingRef.current?.send({
      type: 'ban-user',
      payload: { targetUserId },
    });
  }, []);

  const unbanUser = useCallback((banId: string) => {
    signalingRef.current?.send({
      type: 'unban-user',
      payload: { banId },
    });
  }, []);

  const dismissError = useCallback(() => {
    setErrorMessage(null);
  }, []);

  const isOwner = Boolean(selfId && ownerId && selfId === ownerId);

  return {
    connectionState,
    hasJoined,
    roomId,
    selfId,
    ownerId,
    isOwner,
    participants,
    bannedUsers,
    nativeBroadcasterAvailable,
    isSharing,
    isNativeBroadcasting,
    activeSourceId,
    activeSourceTitle,
    hasLocalAudio,
    localAudioLabel,
    captureSurface,
    activeViewerCount,
    broadcastStats,
    watchingBroadcasterId,
    remoteStream,
    hasRemoteAudio,
    streamStats,
    errorMessage,
    startSharing,
    startNativeSharing,
    changeSource,
    changeNativeSource,
    updateNativeQuality,
    switchDesktopAudioSource,
    stopSharing,
    watchBroadcaster,
    stopWatching,
    updateViewerConstraints,
    kickUser,
    banUser,
    unbanUser,
    dismissError,
  };
}
