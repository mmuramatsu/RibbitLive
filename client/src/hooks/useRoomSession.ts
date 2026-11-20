import { useCallback, useEffect, useRef, useState } from 'react';
import type { CapturePreset, RoomParticipant, ServerToClientMessage } from '@ssp/shared';
import type { DesktopAudioChoice } from '../services/nativeAudio';
import {
  isNativeBroadcasterSupported,
  type NativeBroadcastStats,
  type NativeQualityOptions,
} from '../services/nativeBroadcaster';
import { SignalingClient, type ConnectionState } from '../services/signalingClient';
import {
  WebRTCManager,
  type CaptureSurface,
  type NativeShareRequest,
  type StreamStats,
} from '../services/webrtcManager';

export interface RoomSessionState {
  connectionState: ConnectionState;
  roomId: string;
  selfId: string;
  participants: RoomParticipant[];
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
  dismissError: () => void;
}

export function useRoomSession(
  roomId: string,
  userName: string,
): RoomSessionState & RoomSessionActions {
  const [connectionState, setConnectionState] = useState<ConnectionState>('connecting');
  const [selfId, setSelfId] = useState('');
  const [participants, setParticipants] = useState<RoomParticipant[]>([]);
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
    const signaling = new SignalingClient({
      onStateChange: (state) => {
        setConnectionState(state);
        if (state === 'error') {
          setErrorMessage('Signaling connection error. Ensure the signaling server is running.');
        }
      },
      onOpen: () => {
        setErrorMessage(null);
        signaling.send({
          type: 'join-room',
          payload: { roomId, userName },
        });
      },
      onMessage: (message: ServerToClientMessage) => {
        const webrtc = webrtcRef.current;
        if (!webrtc) return;

        switch (message.type) {
          case 'room-state': {
            if (message.payload.selfId) {
              setSelfId(message.payload.selfId);
              webrtc.setSelfId(message.payload.selfId);
            }
            setParticipants(message.payload.users);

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

          case 'error': {
            setErrorMessage(message.payload.message);
            break;
          }
        }
      },
      onClose: () => {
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

  const dismissError = useCallback(() => {
    setErrorMessage(null);
  }, []);

  return {
    connectionState,
    roomId,
    selfId,
    participants,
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
    dismissError,
  };
}
