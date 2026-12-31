import type { UnlistenFn } from '@tauri-apps/api/event';
import {
  CAPTURE_PRESETS,
  DEFAULT_ICE_SERVERS,
  type CapturePreset,
  type ClientToServerMessage,
  type IceCandidatePayload,
  type IceServerConfig,
  type PeerRole,
  type SessionDescriptionPayload,
} from '@ribbitlive/shared';
import {
  isNativeAudioAvailable,
  prepareNativeAudioContext,
  resolveCaptureTarget,
  startNativeSystemAudio,
  type DesktopAudioChoice,
  type NativeAudioCapture,
  type NativeAudioMode,
} from './nativeAudio';
import {
  addNativeViewer,
  changeNativeSource as invokeChangeNativeSource,
  getNativeBroadcastStats,
  handleNativeAnswer,
  handleNativeIce,
  NATIVE_QUALITY_PRESETS,
  onNativeSignal,
  removeNativeViewer,
  setNativeAudioSource,
  startNativeBroadcast,
  stopNativeBroadcast,
  updateNativeQuality as invokeUpdateNativeQuality,
  updateNativeViewerConstraints,
  type NativeBroadcastStats,
  type NativeCodecChoice,
  type NativeIceServer,
  type NativeQualityOptions,
  type NativeQualityPresetId,
  type NativeSignalEvent,
} from './nativeBroadcaster';

export interface StreamStats {
  width: number;
  height: number;
  fps: number;
  bitrateKbps: number;
  hasAudioTrack: boolean;
  audioBitrateKbps: number;
  audioPacketsReceived: number;
  rttMs: number | null;
  connectionState: RTCPeerConnectionState;
}

export type CaptureSurface = 'monitor' | 'window' | 'browser' | 'unknown';

export interface NativeShareRequest {
  sourceId: string;
  presetId: NativeQualityPresetId;
  bitrateKbps: number;
  codec: NativeCodecChoice;
  audioChoice: DesktopAudioChoice;
  fallbackToBrowserOnFailure?: boolean;
}

export interface WebRTCManagerCallbacks {
  sendSignal: (message: ClientToServerMessage) => void;
  onSharingChange: (
    isSharing: boolean,
    activeViewerCount: number,
    hasAudio: boolean,
    captureSurface: CaptureSurface | null,
    localAudioLabel: string | null,
    meta?: {
      isNative: boolean;
      sourceId: string | null;
      sourceTitle: string | null;
    },
  ) => void;
  onRemoteStreamChange: (
    broadcasterId: string | null,
    stream: MediaStream | null,
    hasAudio: boolean,
  ) => void;
  onStreamStatsChange: (stats: StreamStats | null) => void;
  onBroadcastStatsChange?: (stats: NativeBroadcastStats | null) => void;
  onError: (message: string) => void;
}

interface PeerConnectionSlot {
  peerId: string;
  pc: RTCPeerConnection;
  pendingIceCandidates: IceCandidatePayload[];
  visible?: boolean;
  requestedMaxWidth?: number;
  requestedMaxHeight?: number;
}

interface ExtendedDisplayMediaOptions extends DisplayMediaStreamOptions {
  systemAudio?: 'include' | 'exclude';
  windowAudio?: 'exclude' | 'system' | 'window';
}

function buildIceServers(): RTCIceServer[] {
  const servers: RTCIceServer[] = DEFAULT_ICE_SERVERS.map((server) => ({
    urls: server.urls,
    ...(server.username ? { username: server.username } : {}),
    ...(server.credential ? { credential: server.credential } : {}),
  }));

  const turnUrl = import.meta.env.VITE_TURN_URL;
  if (turnUrl) {
    servers.push({
      urls: turnUrl,
      ...(import.meta.env.VITE_TURN_USERNAME
        ? { username: import.meta.env.VITE_TURN_USERNAME }
        : {}),
      ...(import.meta.env.VITE_TURN_CREDENTIAL
        ? { credential: import.meta.env.VITE_TURN_CREDENTIAL }
        : {}),
    });
  }

  return servers;
}

/**
 * Enhances the Opus a=fmtp line in SDP to preserve stereo music/system audio
 * instead of Chromium's default mono low-bitrate voice profile.
 */
function enhanceOpusSdp(sdp: string): string {
  const rtpmapMatch = /^a=rtpmap:(\d+)\s+opus\/48000/im.exec(sdp);
  if (!rtpmapMatch?.[1]) {
    return sdp;
  }

  const payloadType = rtpmapMatch[1];
  const fmtpRegex = new RegExp(`^(a=fmtp:${payloadType}\\s+)(.+)$`, 'im');

  if (!fmtpRegex.test(sdp)) {
    return sdp;
  }

  return sdp.replace(fmtpRegex, (_full, prefix: string, params: string) => {
    const cleanParams = params.replace(/\r$/, '');
    const additions: string[] = [];
    if (!/\bstereo=/.test(cleanParams)) {
      additions.push('stereo=1');
    }
    if (!/\bsprop-stereo=/.test(cleanParams)) {
      additions.push('sprop-stereo=1');
    }
    if (!/\bmaxaveragebitrate=/.test(cleanParams)) {
      additions.push('maxaveragebitrate=128000');
    }
    if (additions.length === 0) {
      return `${prefix}${params}`;
    }
    const trailingCr = params.endsWith('\r') ? '\r' : '';
    return `${prefix}${cleanParams};${additions.join(';')}${trailingCr}`;
  });
}

function computeViewerScaleDown(
  capW: number,
  capH: number,
  reqW?: number,
  reqH?: number,
): number {
  if (!reqW || !reqH || capW <= 0 || capH <= 0 || reqW <= 0 || reqH <= 0) {
    return 1;
  }
  const raw = Math.max(capW / reqW, capH / reqH);
  if (!Number.isFinite(raw) || raw < 1.25) {
    return 1;
  }
  const maxAllowedW = Math.max(capW / 320, 1);
  const maxAllowedH = Math.max(capH / 180, 1);
  const capped = Math.min(raw, maxAllowedW, maxAllowedH, 4);
  for (const step of [4, 3, 2.5, 2, 1.5, 1.25]) {
    if (capped >= step) {
      return step;
    }
  }
  return 1;
}

function streamStatsEqual(a: StreamStats | null, b: StreamStats): boolean {
  if (!a) return false;
  return (
    a.width === b.width &&
    a.height === b.height &&
    a.fps === b.fps &&
    a.bitrateKbps === b.bitrateKbps &&
    a.hasAudioTrack === b.hasAudioTrack &&
    a.audioBitrateKbps === b.audioBitrateKbps &&
    a.audioPacketsReceived === b.audioPacketsReceived &&
    a.rttMs === b.rttMs &&
    a.connectionState === b.connectionState
  );
}

/**
 * Manages Selective P2P Mesh WebRTC connections (SRS Section 1.3, 3.2, 3.3):
 * - Broadcaster side: creates an outbound RTCPeerConnection ONLY when a viewer
 *   explicitly sends a `watch-request`, and tears it down immediately on
 *   `stop-watching`, viewer disconnect, or stop-sharing.
 * - Viewer side: holds at most one inbound RTCPeerConnection for the selected
 *   broadcaster, supports switching broadcasters cleanly, and polls `getStats()`.
 */
export class WebRTCManager {
  private readonly callbacks: WebRTCManagerCallbacks;
  private iceServers: RTCIceServer[];
  private selfId = '';

  // Broadcaster state (WebView2 / Browser path)
  private localStream: MediaStream | null = null;
  private activeVideoTrack: MediaStreamTrack | null = null;
  private nativeAudio: NativeAudioCapture | null = null;
  private localAudioLabel: string | null = null;
  private lastVideoTrackLabel = '';
  private captureSurface: CaptureSurface | null = null;
  private readonly outboundSlots = new Map<string, PeerConnectionSlot>();

  // Broadcaster state (Native Rust WGC + libwebrtc path)
  private nativeActive = false;
  private nativeHasAudio = false;
  private nativeViewerCount = 0;
  private nativeSourceId: string | null = null;
  private nativeSourceTitle: string | null = null;
  private nativeUnlisten: UnlistenFn | null = null;
  private nativeStatsTimer: number | null = null;
  private nativeStatsVisibilityHandler: (() => void) | null = null;
  private nativeStatsFetchedIdle = false;
  private nativeStatsInFlight = false;
  private nativeStatsPendingForce = false;
  private nativeSessionGen = 0;

  // Viewer state
  private watchingBroadcasterId: string | null = null;
  private inboundSlot: PeerConnectionSlot | null = null;
  private remoteStream: MediaStream | null = null;
  private earlyInboundCandidates = new Map<string, IceCandidatePayload[]>();
  private statsTimer: number | null = null;
  private statsVisibilityHandler: (() => void) | null = null;
  private lastEmittedStreamStats: StreamStats | null = null;
  private lastVideoBytes = 0;
  private lastVideoTimestamp = 0;
  private lastAudioBytes = 0;
  private lastAudioTimestamp = 0;
  private viewerConstraints: { visible: boolean; maxWidth?: number; maxHeight?: number } = {
    visible: true,
  };
  private lastSentConstraintsKey: string | null = null;

  constructor(callbacks: WebRTCManagerCallbacks) {
    this.callbacks = callbacks;
    this.iceServers = buildIceServers();
  }

  setSelfId(id: string): void {
    this.selfId = id;
  }

  setIceServers(servers: IceServerConfig[]): void {
    if (!Array.isArray(servers) || servers.length === 0) {
      return;
    }
    const next: RTCIceServer[] = servers
      .filter((s) => (Array.isArray(s.urls) ? s.urls.length > 0 : Boolean(s.urls)))
      .map((s) => ({
        urls: Array.isArray(s.urls) ? [...s.urls] : s.urls,
        ...(s.username ? { username: s.username } : {}),
        ...(typeof s.credential === 'string' ? { credential: s.credential } : {}),
      }));
    if (next.length === 0) {
      return;
    }

    const turnUrl = import.meta.env.VITE_TURN_URL;
    if (turnUrl) {
      const alreadyHasTurn = next.some((s) =>
        (Array.isArray(s.urls) ? s.urls : [s.urls]).some((u) => u === turnUrl),
      );
      if (!alreadyHasTurn) {
        next.push({
          urls: turnUrl,
          ...(import.meta.env.VITE_TURN_USERNAME
            ? { username: import.meta.env.VITE_TURN_USERNAME }
            : {}),
          ...(import.meta.env.VITE_TURN_CREDENTIAL
            ? { credential: import.meta.env.VITE_TURN_CREDENTIAL }
            : {}),
        });
      }
    }

    this.iceServers = next;
  }

  isSharing(): boolean {
    return this.nativeActive || this.localStream !== null;
  }

  isNativeBroadcasting(): boolean {
    return this.nativeActive;
  }

  hasLocalAudio(): boolean {
    if (this.nativeActive) {
      return this.nativeHasAudio;
    }
    return Boolean(
      this.localStream
        ?.getAudioTracks()
        .some((track) => track.readyState === 'live' && track.enabled),
    );
  }

  private buildNativeIceServers(): NativeIceServer[] {
    return this.iceServers.map((s) => ({
      urls: Array.isArray(s.urls) ? s.urls : [s.urls],
      ...(s.username ? { username: s.username } : {}),
      ...(typeof s.credential === 'string' ? { password: s.credential } : {}),
    }));
  }

  private async pollNativeBroadcastStats(force = false): Promise<void> {
    if (!this.nativeActive) {
      this.stopNativeStatsPolling();
      return;
    }
    if (this.nativeStatsInFlight) {
      if (force) {
        this.nativeStatsPendingForce = true;
      }
      return;
    }
    if (!force && typeof document !== 'undefined' && document.hidden) {
      return;
    }
    if (!force && this.nativeViewerCount === 0 && this.nativeStatsFetchedIdle) {
      return;
    }
    this.nativeStatsInFlight = true;
    const gen = this.nativeSessionGen;
    try {
      const stats = await getNativeBroadcastStats();
      if (!this.nativeActive || this.nativeSessionGen !== gen) return;
      // Only latch idle stats once the first WGC frame has reported real capture dimensions,
      // otherwise the sidebar stays stuck at 0x0 ("Capturing · Standby") until a viewer joins.
      this.nativeStatsFetchedIdle =
        stats.viewerCount === 0 && stats.captureWidth > 0 && stats.captureHeight > 0;
      this.callbacks.onBroadcastStatsChange?.(stats.isActive ? stats : null);
    } catch {
      // Ignore transient stats polling errors while stopping
    } finally {
      if (this.nativeSessionGen === gen) {
        this.nativeStatsInFlight = false;
        if (this.nativeStatsPendingForce && this.nativeActive) {
          this.nativeStatsPendingForce = false;
          void this.pollNativeBroadcastStats(true);
        }
      }
    }
  }

  private startNativeStatsPolling(): void {
    this.stopNativeStatsPolling();
    this.nativeSessionGen += 1;
    this.nativeStatsFetchedIdle = false;

    const scheduleTimer = () => {
      if (this.nativeStatsTimer !== null) {
        window.clearInterval(this.nativeStatsTimer);
        this.nativeStatsTimer = null;
      }
      if (!this.nativeActive) return;
      if (typeof document !== 'undefined' && document.hidden) return;
      this.nativeStatsTimer = window.setInterval(() => {
        void this.pollNativeBroadcastStats(false);
      }, 3000);
    };

    const handleVisibility = () => {
      if (!this.nativeActive) return;
      if (document.hidden) {
        if (this.nativeStatsTimer !== null) {
          window.clearInterval(this.nativeStatsTimer);
          this.nativeStatsTimer = null;
        }
      } else {
        void this.pollNativeBroadcastStats(this.nativeViewerCount > 0 || !this.nativeStatsFetchedIdle);
        scheduleTimer();
      }
    };

    if (typeof document !== 'undefined') {
      this.nativeStatsVisibilityHandler = handleVisibility;
      document.addEventListener('visibilitychange', handleVisibility);
    }

    void this.pollNativeBroadcastStats(true);
    scheduleTimer();
  }

  private stopNativeStatsPolling(): void {
    this.nativeSessionGen += 1;
    if (this.nativeStatsTimer !== null) {
      window.clearInterval(this.nativeStatsTimer);
      this.nativeStatsTimer = null;
    }
    if (this.nativeStatsVisibilityHandler && typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', this.nativeStatsVisibilityHandler);
      this.nativeStatsVisibilityHandler = null;
    }
    this.nativeStatsFetchedIdle = false;
    this.nativeStatsInFlight = false;
    this.nativeStatsPendingForce = false;
    this.callbacks.onBroadcastStatsChange?.(null);
  }

  private handleNativeSignalEvent(event: NativeSignalEvent): void {
    if (!this.nativeActive) {
      return;
    }
    switch (event.kind) {
      case 'offer':
        this.callbacks.sendSignal({
          type: 'webrtc-offer',
          payload: {
            targetId: event.viewerId,
            senderId: this.selfId,
            sdp: {
              type: 'offer',
              sdp: event.sdp,
            },
          },
        });
        break;

      case 'iceCandidate':
        this.callbacks.sendSignal({
          type: 'ice-candidate',
          payload: {
            targetId: event.viewerId,
            senderId: this.selfId,
            senderRole: 'broadcaster',
            candidate: {
              candidate: event.candidate.candidate,
              sdpMid: event.candidate.sdpMid ?? '0',
              sdpMLineIndex: event.candidate.sdpMLineIndex ?? 0,
            },
          },
        });
        break;

      case 'viewerState':
        if (event.state === 'failed' || event.state === 'closed') {
          void removeNativeViewer(event.viewerId)
            .then((count) => {
              if (!this.nativeActive) return;
              this.nativeViewerCount = count;
              this.nativeStatsFetchedIdle = false;
              this.notifySharingState();
              void this.pollNativeBroadcastStats(true);
            })
            .catch(() => {});
        }
        break;

      case 'captureEnded':
        this.stopSharing(true);
        if (event.reason) {
          this.callbacks.onError(event.reason);
        }
        break;

      case 'audioChanged':
        this.nativeHasAudio = event.hasAudio;
        this.localAudioLabel = event.audioLabel;
        this.notifySharingState();
        break;

      case 'error':
        this.callbacks.onError(event.message);
        break;
    }
  }

  async startNativeSharing(request: NativeShareRequest): Promise<boolean> {
    if (this.nativeActive) {
      return this.changeNativeSource(request);
    }
    if (this.localStream) {
      this.stopSharing(false);
    }

    const preset = NATIVE_QUALITY_PRESETS[request.presetId];

    // Attach signaling listener BEFORE invoking start_broadcast so early events are never missed.
    if (this.nativeUnlisten) {
      this.nativeUnlisten();
      this.nativeUnlisten = null;
    }
    try {
      this.nativeUnlisten = await onNativeSignal((event) => {
        this.handleNativeSignalEvent(event);
      });

      const result = await startNativeBroadcast({
        sourceId: request.sourceId,
        maxWidth: preset.maxWidth,
        maxHeight: preset.maxHeight,
        maxFps: preset.maxFps,
        contentHint: preset.contentHint,
        bitrateKbps: request.bitrateKbps,
        codec: request.codec,
        audioChoice: request.audioChoice,
        iceServers: this.buildNativeIceServers(),
      });

      this.nativeActive = true;
      this.nativeViewerCount = 0;
      this.nativeSourceId = result.sourceId;
      this.nativeSourceTitle = result.sourceTitle;
      this.nativeHasAudio = result.hasAudio;
      this.localAudioLabel = result.audioLabel;
      this.captureSurface = result.sourceKind === 'window' ? 'window' : 'monitor';

      this.callbacks.sendSignal({
        type: 'share-status',
        payload: {
          userId: this.selfId,
          isSharing: true,
        },
      });
      this.notifySharingState();
      this.startNativeStatsPolling();

      if (result.audioWarning) {
        this.callbacks.onError(result.audioWarning);
      }
      return true;
    } catch (err) {
      if (this.nativeUnlisten) {
        this.nativeUnlisten();
        this.nativeUnlisten = null;
      }
      const detail = err instanceof Error ? err.message : String(err);
      console.error('[Ribbit Live] Native broadcaster start failed:', err);

      if (request.fallbackToBrowserOnFailure) {
        this.callbacks.onError(
          `Native capture failed (${detail}). Falling back to browser capture...`,
        );
        const legacyPreset: CapturePreset['id'] = preset.maxFps >= 60 ? '1080p60' : '1080p30';
        return this.startSharing(legacyPreset, request.audioChoice);
      }

      this.callbacks.onError(`Could not start native screen capture: ${detail}`);
      return false;
    }
  }

  async changeNativeSource(request: NativeShareRequest): Promise<boolean> {
    if (!this.nativeActive) {
      return this.startNativeSharing(request);
    }

    const preset = NATIVE_QUALITY_PRESETS[request.presetId];
    try {
      const result = await invokeChangeNativeSource({
        sourceId: request.sourceId,
        maxWidth: preset.maxWidth,
        maxHeight: preset.maxHeight,
        maxFps: preset.maxFps,
        contentHint: preset.contentHint,
        bitrateKbps: request.bitrateKbps,
        audioChoice: request.audioChoice,
      });

      this.nativeSourceId = result.sourceId;
      this.nativeSourceTitle = result.sourceTitle;
      this.nativeHasAudio = result.hasAudio;
      this.localAudioLabel = result.audioLabel;
      this.captureSurface = result.sourceKind === 'window' ? 'window' : 'monitor';
      this.nativeStatsFetchedIdle = false;
      this.notifySharingState();
      void this.pollNativeBroadcastStats(true);

      if (result.audioWarning) {
        this.callbacks.onError(result.audioWarning);
      }
      return true;
    } catch (err) {
      const detail = err instanceof Error ? err.message : String(err);
      this.callbacks.onError(`Could not switch screen source: ${detail}`);
      return false;
    }
  }

  async updateNativeQuality(options: NativeQualityOptions): Promise<void> {
    if (!this.nativeActive) return;
    try {
      await invokeUpdateNativeQuality(options);
      this.nativeStatsFetchedIdle = false;
      if (this.nativeViewerCount > 0) {
        void this.pollNativeBroadcastStats(true);
      }
    } catch (err) {
      console.warn('[Ribbit Live] updateNativeQuality failed:', err);
    }
  }

  private formatNativeAudioLabel(
    mode: NativeAudioMode,
    targetLabel: string | null,
    targetPid: number | null,
  ): string {
    if (mode === 'app-loopback') {
      return `${targetLabel ?? `PID ${targetPid ?? ''}`} (app only)`;
    }
    if (mode === 'process-loopback') {
      return 'System (no echo)';
    }
    return 'System audio';
  }

  private async resolveDesktopAudioTarget(
    choice: DesktopAudioChoice,
    videoTrackLabel: string,
  ): Promise<{ targetPid: number | null; targetLabel: string | null }> {
    if (choice.kind === 'app') {
      return { targetPid: choice.pid, targetLabel: choice.label };
    }
    if (choice.kind === 'auto') {
      const matched = await resolveCaptureTarget(videoTrackLabel);
      if (matched) {
        return { targetPid: matched.pid, targetLabel: matched.name };
      }
      return { targetPid: null, targetLabel: null };
    }
    return { targetPid: null, targetLabel: null };
  }

  private findSenderByKind(
    pc: RTCPeerConnection,
    kind: 'video' | 'audio',
  ): RTCRtpSender | null {
    if (typeof pc.getTransceivers === 'function') {
      const transceiver = pc
        .getTransceivers()
        .find((t) => t.receiver.track?.kind === kind || t.sender.track?.kind === kind);
      if (transceiver) {
        return transceiver.sender;
      }
    }
    return pc.getSenders().find((s) => s.track?.kind === kind) ?? null;
  }

  private async renegotiateOutboundPeer(viewerId: string, slot: PeerConnectionSlot): Promise<void> {
    try {
      const offer = await slot.pc.createOffer();
      if (this.outboundSlots.get(viewerId) !== slot) {
        return;
      }
      await slot.pc.setLocalDescription(offer);
      if (this.outboundSlots.get(viewerId) !== slot || !offer.sdp) {
        return;
      }
      this.callbacks.sendSignal({
        type: 'webrtc-offer',
        payload: {
          targetId: viewerId,
          senderId: this.selfId,
          sdp: {
            type: 'offer',
            sdp: offer.sdp,
          },
        },
      });
    } catch (err) {
      console.warn(`[Ribbit Live] Failed to renegotiate outbound peer ${viewerId}:`, err);
    }
  }

  private async syncAudioTrackToOutboundPeers(audioTrack: MediaStreamTrack | null): Promise<void> {
    const stream = this.localStream;
    if (!stream) return;

    const tasks: Promise<void>[] = [];
    for (const [viewerId, slot] of this.outboundSlots.entries()) {
      const sender = this.findSenderByKind(slot.pc, 'audio');
      if (sender) {
        tasks.push(
          sender.replaceTrack(audioTrack).catch((err) => {
            console.warn(`[Ribbit Live] replaceTrack(audio) failed for viewer ${viewerId}:`, err);
          }),
        );
      } else if (audioTrack) {
        slot.pc.addTrack(audioTrack, stream);
        tasks.push(this.renegotiateOutboundPeer(viewerId, slot));
      }
    }
    await Promise.all(tasks);
  }

  private configureAudioTrack(audioTrack: MediaStreamTrack, isNative: boolean): void {
    audioTrack.enabled = true;
    if ('contentHint' in audioTrack) {
      audioTrack.contentHint = 'music';
    }
    // Best-effort disable speech-oriented AEC/NS/AGC on browser-captured display audio
    // (not needed for synthetic AudioWorklet tracks from native WASAPI capture).
    if (!isNative && typeof audioTrack.applyConstraints === 'function') {
      void audioTrack
        .applyConstraints({
          echoCancellation: false,
          noiseSuppression: false,
          autoGainControl: false,
        })
        .catch(() => {
          // Ignore if browser/OS does not allow changing display audio constraints.
        });
    }
    audioTrack.addEventListener('ended', () => {
      if (this.localStream?.getAudioTracks().includes(audioTrack)) {
        this.notifySharingState();
      }
    });
  }

  private extractCaptureSurface(videoTrack: MediaStreamTrack): CaptureSurface {
    const rawSurface = (videoTrack.getSettings() as MediaTrackSettings & {
      displaySurface?: string;
    }).displaySurface;
    return rawSurface === 'monitor' || rawSurface === 'window' || rawSurface === 'browser'
      ? rawSurface
      : 'unknown';
  }

  private async captureDisplayMedia(
    preset: CapturePreset,
    useNativeAudio: boolean,
  ): Promise<{ stream: MediaStream; audioWarning: string | null } | null> {
    const videoConstraints: MediaTrackConstraints = {
      width: { ideal: preset.width },
      height: { ideal: preset.height },
      frameRate: { ideal: preset.frameRate, max: preset.frameRate },
    };

    const preferredOptions: ExtendedDisplayMediaOptions = useNativeAudio
      ? {
          // Desktop (Tauri): capture video via WebView2 getDisplayMedia and attach
          // native OS WASAPI loopback audio separately (bypasses Chromium's 7.1 loopback bug).
          video: videoConstraints,
          audio: false,
        }
      : {
          video: videoConstraints,
          // Use standard boolean `audio: true` in getDisplayMedia(); passing microphone
          // processing constraints here can trigger `Could not start audio source` on
          // Windows Chromium/Brave. Processing flags are applied non-fatally post-capture.
          audio: true,
          // Surface system/window audio capture toggles in Chromium pickers (SRS NFR-3.2).
          systemAudio: 'include',
          windowAudio: 'system',
        };

    let stream: MediaStream;
    let audioWarning: string | null = null;
    try {
      stream = await navigator.mediaDevices.getDisplayMedia(preferredOptions);
    } catch (err) {
      if (err instanceof DOMException && err.name === 'NotAllowedError') {
        // User dismissed or cancelled browser screen picker — not an app error.
        return null;
      }

      // Fallback for browsers that reject extended display options or video constraints.
      if (
        err instanceof TypeError ||
        (err instanceof DOMException && err.name === 'OverconstrainedError')
      ) {
        try {
          stream = await navigator.mediaDevices.getDisplayMedia({
            video: true,
            audio: !useNativeAudio,
          });
        } catch (fallbackErr) {
          if (fallbackErr instanceof DOMException && fallbackErr.name === 'NotAllowedError') {
            return null;
          }
          console.error('[Ribbit Live] getDisplayMedia fallback failed:', fallbackErr);
          const name = fallbackErr instanceof DOMException ? fallbackErr.name : 'Error';
          const message =
            fallbackErr instanceof Error ? fallbackErr.message : 'Failed to start screen capture.';
          this.callbacks.onError(`Could not capture screen (${name}): ${message}`);
          return null;
        }
      } else if (!useNativeAudio && err instanceof DOMException && err.name === 'NotReadableError') {
        // The OS audio loopback failed to open (on Windows this is Chromium's WASAPI
        // loopback rejecting a multi-channel 5.1/7.1 default output device). Video
        // capture itself was fine, so don't abort the whole share: retry video-only.
        console.warn('[Ribbit Live] System audio capture failed, retrying video-only:', err);
        try {
          stream = await navigator.mediaDevices.getDisplayMedia({
            video: videoConstraints,
            audio: false,
          });
        } catch (retryErr) {
          if (retryErr instanceof DOMException && retryErr.name === 'NotAllowedError') {
            return null;
          }
          console.error('[Ribbit Live] Video-only getDisplayMedia retry failed:', retryErr);
          const name = retryErr instanceof DOMException ? retryErr.name : 'Error';
          const message =
            retryErr instanceof Error ? retryErr.message : 'Failed to start screen capture.';
          this.callbacks.onError(`Could not capture screen (${name}): ${message}`);
          return null;
        }
        audioWarning =
          'Sharing video without audio: the browser could not start the system audio source. ' +
          'Your default Windows playback device is likely set to 5.1/7.1 surround, which ' +
          'Chromium cannot loopback-capture. Set it to 2-channel Stereo (Sound settings / ' +
          'mmsys.cpl > Configure, or disable 7.1 Surround in Logitech G HUB), or share a ' +
          'browser tab with "Share tab audio" instead.';
      } else {
        console.error('[Ribbit Live] getDisplayMedia failed:', err);
        const name = err instanceof DOMException ? err.name : 'Error';
        const message = err instanceof Error ? err.message : 'Failed to start screen capture.';
        this.callbacks.onError(`Could not capture screen (${name}): ${message}`);
        return null;
      }
    }

    const videoTrack = stream.getVideoTracks()[0];
    if (!videoTrack) {
      stream.getTracks().forEach((track) => track.stop());
      this.callbacks.onError('No video track was returned by the display capture picker.');
      return null;
    }

    return { stream, audioWarning };
  }

  getWatchingBroadcasterId(): string | null {
    return this.watchingBroadcasterId;
  }

  // ---------------------------------------------------------------------------
  // Broadcaster API (SRS Section 3.2)
  // ---------------------------------------------------------------------------

  async startSharing(
    presetId: CapturePreset['id'] = '1080p30',
    audioChoice: DesktopAudioChoice = { kind: 'auto' },
  ): Promise<boolean> {
    if (!navigator.mediaDevices || typeof navigator.mediaDevices.getDisplayMedia !== 'function') {
      this.callbacks.onError(
        'Screen capture is unavailable. Modern browsers require HTTPS (or http://localhost) for getDisplayMedia().',
      );
      return false;
    }

    if (this.localStream) {
      return this.changeSource(presetId, audioChoice);
    }

    const preset = CAPTURE_PRESETS[presetId];
    const useNativeAudio = isNativeAudioAvailable();
    const wantsNativeAudio = useNativeAudio && audioChoice.kind !== 'off';
    // Create and unlock AudioContext inside the user-gesture handler BEFORE awaiting
    // getDisplayMedia() so WebView2 never leaves it suspended after the picker closes.
    const preparedAudioCtx = wantsNativeAudio ? prepareNativeAudioContext() : null;

    const cleanupPreparedAudio = () => {
      if (preparedAudioCtx) {
        void preparedAudioCtx.close().catch(() => {});
      }
    };

    const captured = await this.captureDisplayMedia(preset, useNativeAudio);
    if (!captured) {
      cleanupPreparedAudio();
      return false;
    }

    const { stream } = captured;
    let { audioWarning } = captured;
    const videoTrack = stream.getVideoTracks()[0]!;

    if ('contentHint' in videoTrack) {
      videoTrack.contentHint = preset.contentHint;
    }

    this.captureSurface = this.extractCaptureSurface(videoTrack);
    this.lastVideoTrackLabel = videoTrack.label ?? '';

    // Desktop (Tauri): attach native WASAPI audio track — either a single app's
    // process tree (excludes Discord/other apps) or all system audio except Ribbit Live.
    if (wantsNativeAudio) {
      try {
        const { targetPid, targetLabel } = await this.resolveDesktopAudioTarget(
          audioChoice,
          this.lastVideoTrackLabel,
        );
        const nativeCapture = await startNativeSystemAudio(targetPid, preparedAudioCtx);
        this.nativeAudio = nativeCapture;
        this.localAudioLabel = this.formatNativeAudioLabel(
          nativeCapture.mode,
          targetLabel,
          nativeCapture.targetPid,
        );
        stream.addTrack(nativeCapture.track);
        console.info(
          `[Ribbit Live] Native audio started (${nativeCapture.mode}, targetPid=${nativeCapture.targetPid ?? 'all'})`,
        );
      } catch (err) {
        console.warn('[Ribbit Live] Native audio capture failed, sharing video-only:', err);
        const detail = err instanceof Error ? err.message : String(err);
        audioWarning = `Sharing video without audio: native audio capture failed (${detail}).`;
      }
    } else {
      cleanupPreparedAudio();
    }

    const audioTrack = stream.getAudioTracks()[0];
    if (audioTrack) {
      this.configureAudioTrack(audioTrack, Boolean(this.nativeAudio));
    }

    // Handle the browser's native floating "Stop sharing" control (FR-2.3).
    this.activeVideoTrack = videoTrack;
    videoTrack.addEventListener(
      'ended',
      () => {
        if (this.activeVideoTrack === videoTrack) {
          this.stopSharing();
        }
      },
      { once: true },
    );

    this.localStream = stream;
    this.callbacks.sendSignal({
      type: 'share-status',
      payload: {
        userId: this.selfId,
        isSharing: true,
      },
    });
    this.notifySharingState();
    if (audioWarning) {
      this.callbacks.onError(audioWarning);
    }
    return true;
  }

  /**
   * Seamlessly switches the shared screen/window (and resolution/FPS preset) while
   * keeping all connected viewers attached via `RTCRtpSender.replaceTrack()`.
   * Cancelling the capture picker leaves the current broadcast untouched.
   */
  async changeSource(
    presetId: CapturePreset['id'] = '1080p30',
    audioChoice: DesktopAudioChoice = { kind: 'auto' },
  ): Promise<boolean> {
    if (!this.localStream) {
      return this.startSharing(presetId, audioChoice);
    }

    if (!navigator.mediaDevices || typeof navigator.mediaDevices.getDisplayMedia !== 'function') {
      return false;
    }

    const preset = CAPTURE_PRESETS[presetId];
    const useNativeAudio = isNativeAudioAvailable();
    const needsNewNativeCapture =
      useNativeAudio && audioChoice.kind !== 'off' && this.nativeAudio === null;
    const preparedAudioCtx = needsNewNativeCapture ? prepareNativeAudioContext() : null;

    const cleanupPreparedAudio = () => {
      if (preparedAudioCtx) {
        void preparedAudioCtx.close().catch(() => {});
      }
    };

    const captured = await this.captureDisplayMedia(preset, useNativeAudio);
    if (!captured) {
      cleanupPreparedAudio();
      return false;
    }

    // Guard in case the user stopped sharing while the picker dialog was open.
    if (!this.localStream) {
      cleanupPreparedAudio();
      captured.stream.getTracks().forEach((track) => track.stop());
      return false;
    }

    const { stream: newStream } = captured;
    let { audioWarning } = captured;
    const newVideoTrack = newStream.getVideoTracks()[0]!;

    if ('contentHint' in newVideoTrack) {
      newVideoTrack.contentHint = preset.contentHint;
    }

    // 1. Replace video track on every connected viewer (zero disconnect / no SDP renegotiation).
    const replaceTasks: Promise<void>[] = [];
    for (const [viewerId, slot] of this.outboundSlots.entries()) {
      const videoSender = this.findSenderByKind(slot.pc, 'video');
      if (videoSender) {
        replaceTasks.push(
          videoSender.replaceTrack(newVideoTrack).catch((err) => {
            console.warn(`[Ribbit Live] replaceTrack(video) failed for viewer ${viewerId}:`, err);
          }),
        );
      }
    }
    await Promise.all(replaceTasks);

    // 2. Swap video track inside `localStream` (for future viewers) and stop the old track.
    const oldVideoTrack = this.activeVideoTrack ?? this.localStream.getVideoTracks()[0] ?? null;
    this.activeVideoTrack = newVideoTrack;
    newVideoTrack.addEventListener(
      'ended',
      () => {
        if (this.activeVideoTrack === newVideoTrack) {
          this.stopSharing();
        }
      },
      { once: true },
    );

    if (oldVideoTrack && oldVideoTrack !== newVideoTrack) {
      this.localStream.removeTrack(oldVideoTrack);
    }
    this.localStream.addTrack(newVideoTrack);
    if (oldVideoTrack && oldVideoTrack !== newVideoTrack) {
      oldVideoTrack.stop();
    }

    this.captureSurface = this.extractCaptureSurface(newVideoTrack);
    this.lastVideoTrackLabel = newVideoTrack.label ?? '';

    // Re-apply per-viewer visibility & resolution scaling for the new source dimensions.
    for (const slot of this.outboundSlots.values()) {
      void this.applyBrowserViewerConstraints(slot);
    }

    // 3. Keep audio synchronized with the new source.
    if (useNativeAudio) {
      if (audioChoice.kind === 'off') {
        cleanupPreparedAudio();
        if (this.nativeAudio) {
          this.nativeAudio.pauseCapture();
          this.localAudioLabel = null;
        }
      } else if (this.nativeAudio) {
        cleanupPreparedAudio();
        // In Auto mode, automatically re-match the newly selected window's app PID.
        if (audioChoice.kind === 'auto' || !this.hasLocalAudio()) {
          await this.switchDesktopAudioSource(audioChoice);
        }
      } else {
        // Stream started with audio Off; start native capture now and add track to live peers.
        try {
          const { targetPid, targetLabel } = await this.resolveDesktopAudioTarget(
            audioChoice,
            this.lastVideoTrackLabel,
          );
          const nativeCapture = await startNativeSystemAudio(targetPid, preparedAudioCtx);
          this.nativeAudio = nativeCapture;
          this.localAudioLabel = this.formatNativeAudioLabel(
            nativeCapture.mode,
            targetLabel,
            nativeCapture.targetPid,
          );
          this.configureAudioTrack(nativeCapture.track, true);
          this.localStream.addTrack(nativeCapture.track);
          await this.syncAudioTrackToOutboundPeers(nativeCapture.track);
        } catch (err) {
          console.warn('[Ribbit Live] Failed to start native audio during Change Source:', err);
          const detail = err instanceof Error ? err.message : String(err);
          audioWarning = `Switched video without audio: native audio failed (${detail}).`;
        }
      }
    } else {
      cleanupPreparedAudio();
      const oldAudioTrack = this.localStream.getAudioTracks()[0] ?? null;
      const newAudioTrack = newStream.getAudioTracks()[0] ?? null;

      if (newAudioTrack) {
        this.configureAudioTrack(newAudioTrack, false);
      }

      if (oldAudioTrack && oldAudioTrack !== newAudioTrack) {
        this.localStream.removeTrack(oldAudioTrack);
      }
      if (newAudioTrack) {
        this.localStream.addTrack(newAudioTrack);
      }

      await this.syncAudioTrackToOutboundPeers(newAudioTrack);

      if (oldAudioTrack && oldAudioTrack !== newAudioTrack) {
        oldAudioTrack.stop();
      }
    }

    this.notifySharingState();
    if (audioWarning) {
      this.callbacks.onError(audioWarning);
    }
    return true;
  }

  stopSharing(notifyServer = true): void {
    if (this.nativeActive) {
      this.nativeActive = false;
      this.nativeViewerCount = 0;
      this.nativeHasAudio = false;
      this.nativeSourceId = null;
      this.nativeSourceTitle = null;
      this.localAudioLabel = null;
      this.captureSurface = null;
      this.stopNativeStatsPolling();

      if (this.nativeUnlisten) {
        this.nativeUnlisten();
        this.nativeUnlisten = null;
      }

      void stopNativeBroadcast().catch(() => {});

      if (notifyServer) {
        this.callbacks.sendSignal({
          type: 'share-status',
          payload: {
            userId: this.selfId,
            isSharing: false,
          },
        });
      }

      this.notifySharingState();
      return;
    }

    const wasSharing = this.localStream !== null;

    for (const viewerId of Array.from(this.outboundSlots.keys())) {
      this.closeOutboundConnection(viewerId);
    }

    if (this.nativeAudio) {
      this.nativeAudio.stop();
      this.nativeAudio = null;
    }
    this.activeVideoTrack = null;
    this.localAudioLabel = null;
    this.lastVideoTrackLabel = '';

    if (this.localStream) {
      for (const track of this.localStream.getTracks()) {
        track.stop();
      }
      this.localStream = null;
    }
    this.captureSurface = null;

    if (wasSharing && notifyServer) {
      this.callbacks.sendSignal({
        type: 'share-status',
        payload: {
          userId: this.selfId,
          isSharing: false,
        },
      });
    }

    this.notifySharingState();
  }

  /**
   * Live-switches the desktop native WASAPI audio source mid-share (e.g. from
   * "All system audio" to "VLC only" or "Off") without interrupting video or
   * disconnecting viewers. If the stream started with audio Off, starts native
   * audio and renegotiates in-place.
   */
  async switchDesktopAudioSource(choice: DesktopAudioChoice): Promise<boolean> {
    if (this.nativeActive) {
      try {
        const status = await setNativeAudioSource(choice);
        this.nativeHasAudio = status.hasAudio;
        this.localAudioLabel = status.audioLabel;
        this.notifySharingState();
        if (status.audioWarning) {
          this.callbacks.onError(status.audioWarning);
        }
        return true;
      } catch (err) {
        const detail = err instanceof Error ? err.message : String(err);
        this.callbacks.onError(`Could not switch audio source: ${detail}`);
        return false;
      }
    }

    if (!isNativeAudioAvailable() || !this.localStream) {
      return false;
    }

    if (!this.nativeAudio) {
      if (choice.kind === 'off') {
        this.localAudioLabel = null;
        this.notifySharingState();
        return true;
      }
      try {
        const { targetPid, targetLabel } = await this.resolveDesktopAudioTarget(
          choice,
          this.lastVideoTrackLabel,
        );
        const nativeCapture = await startNativeSystemAudio(targetPid);
        if (!this.localStream) {
          nativeCapture.stop();
          return false;
        }
        this.nativeAudio = nativeCapture;
        this.localAudioLabel = this.formatNativeAudioLabel(
          nativeCapture.mode,
          targetLabel,
          nativeCapture.targetPid,
        );
        this.configureAudioTrack(nativeCapture.track, true);
        this.localStream.addTrack(nativeCapture.track);
        await this.syncAudioTrackToOutboundPeers(nativeCapture.track);
        this.notifySharingState();
        return true;
      } catch (err) {
        const detail = err instanceof Error ? err.message : String(err);
        this.callbacks.onError(`Could not enable audio source: ${detail}`);
        return false;
      }
    }

    if (choice.kind === 'off') {
      this.nativeAudio.pauseCapture();
      this.localAudioLabel = null;
      this.notifySharingState();
      return true;
    }

    try {
      const { targetPid, targetLabel } = await this.resolveDesktopAudioTarget(
        choice,
        this.lastVideoTrackLabel,
      );
      const format = await this.nativeAudio.switchTarget(targetPid);
      this.localAudioLabel = this.formatNativeAudioLabel(
        format.mode,
        targetLabel,
        format.targetPid,
      );
      this.notifySharingState();
      return true;
    } catch (err) {
      const detail = err instanceof Error ? err.message : String(err);
      this.callbacks.onError(`Could not switch audio source: ${detail}`);
      return false;
    }
  }

  async handleWatchRequest(viewerId: string): Promise<void> {
    if (this.nativeActive) {
      try {
        const count = await addNativeViewer(viewerId);
        if (!this.nativeActive) return;
        this.nativeViewerCount = count;
        this.nativeStatsFetchedIdle = false;
        this.notifySharingState();
        void this.pollNativeBroadcastStats(true);
      } catch (err) {
        const message = err instanceof Error ? err.message : 'Failed to connect viewer.';
        this.callbacks.onError(message);
      }
      return;
    }

    if (!this.localStream) {
      return;
    }

    // Replace any existing connection for the same viewer cleanly.
    this.closeOutboundConnection(viewerId);

    const pc = new RTCPeerConnection({ iceServers: this.iceServers });
    const slot: PeerConnectionSlot = {
      peerId: viewerId,
      pc,
      pendingIceCandidates: [],
    };
    this.outboundSlots.set(viewerId, slot);

    for (const track of this.localStream.getTracks()) {
      pc.addTrack(track, this.localStream);
    }

    pc.addEventListener('icecandidate', (event) => {
      if (!event.candidate || this.outboundSlots.get(viewerId) !== slot) {
        return;
      }
      this.callbacks.sendSignal({
        type: 'ice-candidate',
        payload: {
          targetId: viewerId,
          senderId: this.selfId,
          candidate: event.candidate.toJSON(),
          senderRole: 'broadcaster',
        },
      });
    });

    pc.addEventListener('connectionstatechange', () => {
      if (this.outboundSlots.get(viewerId) !== slot) {
        return;
      }
      if (pc.connectionState === 'failed' || pc.connectionState === 'closed') {
        this.closeOutboundConnection(viewerId);
        this.notifySharingState();
      }
    });

    try {
      const offer = await pc.createOffer();
      if (this.outboundSlots.get(viewerId) !== slot) {
        return;
      }
      await pc.setLocalDescription(offer);
      if (this.outboundSlots.get(viewerId) !== slot || !offer.sdp) {
        return;
      }

      this.callbacks.sendSignal({
        type: 'webrtc-offer',
        payload: {
          targetId: viewerId,
          senderId: this.selfId,
          sdp: {
            type: 'offer',
            sdp: offer.sdp,
          },
        },
      });
      this.notifySharingState();
    } catch (err) {
      this.closeOutboundConnection(viewerId);
      this.notifySharingState();
      const message = err instanceof Error ? err.message : 'Failed to create WebRTC offer.';
      this.callbacks.onError(message);
    }
  }

  async handleAnswer(viewerId: string, sdp: SessionDescriptionPayload): Promise<void> {
    if (this.nativeActive) {
      if (!sdp.sdp) return;
      try {
        await handleNativeAnswer(viewerId, sdp.sdp);
      } catch (err) {
        const message = err instanceof Error ? err.message : 'Failed to apply SDP answer.';
        this.callbacks.onError(message);
      }
      return;
    }

    const slot = this.outboundSlots.get(viewerId);
    if (!slot) {
      return;
    }

    try {
      await slot.pc.setRemoteDescription(new RTCSessionDescription(sdp));
      await this.flushPendingIceCandidates(slot);
      // Re-apply any viewer constraints that arrived while the answer was still in flight.
      if (
        slot.visible !== undefined ||
        (slot.requestedMaxWidth !== undefined && slot.requestedMaxHeight !== undefined)
      ) {
        await this.applyBrowserViewerConstraints(slot);
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to apply SDP answer.';
      this.callbacks.onError(message);
    }
  }

  handleStopWatching(viewerId: string): void {
    if (this.nativeActive) {
      void removeNativeViewer(viewerId)
        .then((count) => {
          if (!this.nativeActive) return;
          this.nativeViewerCount = count;
          this.nativeStatsFetchedIdle = false;
          this.notifySharingState();
          void this.pollNativeBroadcastStats(true);
        })
        .catch(() => {});
      return;
    }

    if (this.outboundSlots.has(viewerId)) {
      this.closeOutboundConnection(viewerId);
      this.notifySharingState();
    }
  }

  async handleViewerConstraints(
    viewerId: string,
    visible: boolean,
    maxWidth?: number,
    maxHeight?: number,
  ): Promise<void> {
    if (this.nativeActive) {
      try {
        await updateNativeViewerConstraints(viewerId, visible, maxWidth, maxHeight);
      } catch {
        // Ignore benign races if viewer disconnected while constraints were in flight
      }
      return;
    }

    const slot = this.outboundSlots.get(viewerId);
    if (!slot) {
      return;
    }
    slot.visible = visible;
    if (maxWidth && maxHeight) {
      slot.requestedMaxWidth = maxWidth;
      slot.requestedMaxHeight = maxHeight;
    }
    await this.applyBrowserViewerConstraints(slot);
  }

  private async applyBrowserViewerConstraints(slot: PeerConnectionSlot): Promise<void> {
    const videoSender = this.findSenderByKind(slot.pc, 'video');
    if (!videoSender || typeof videoSender.getParameters !== 'function') {
      return;
    }
    try {
      const params = videoSender.getParameters();
      if (!params.encodings || params.encodings.length === 0) {
        params.encodings = [{}];
      }
      const settings = this.activeVideoTrack?.getSettings();
      const capW = settings?.width ?? 0;
      const capH = settings?.height ?? 0;
      const scale = computeViewerScaleDown(
        capW,
        capH,
        slot.requestedMaxWidth,
        slot.requestedMaxHeight,
      );
      const isVisible = slot.visible ?? true;
      for (const enc of params.encodings) {
        enc.active = isVisible;
        enc.scaleResolutionDownBy = scale;
      }
      await videoSender.setParameters(params);
    } catch {
      // Ignore if browser rejects setParameters during teardown or before negotiation finishes
    }
  }

  private closeOutboundConnection(viewerId: string): void {
    const slot = this.outboundSlots.get(viewerId);
    if (!slot) return;
    this.outboundSlots.delete(viewerId);
    slot.pc.ontrack = null;
    slot.pc.onicecandidate = null;
    slot.pc.onconnectionstatechange = null;
    slot.pc.close();
  }

  private notifySharingState(): void {
    this.callbacks.onSharingChange(
      this.isSharing(),
      this.nativeActive ? this.nativeViewerCount : this.outboundSlots.size,
      this.hasLocalAudio(),
      this.captureSurface,
      this.localAudioLabel,
      {
        isNative: this.nativeActive,
        sourceId: this.nativeSourceId,
        sourceTitle: this.nativeSourceTitle,
      },
    );
  }

  // ---------------------------------------------------------------------------
  // Viewer API (SRS Section 3.3)
  // ---------------------------------------------------------------------------

  watchBroadcaster(broadcasterId: string): void {
    if (broadcasterId === this.selfId) {
      return;
    }

    if (this.watchingBroadcasterId) {
      this.stopWatching(true);
    }

    this.watchingBroadcasterId = broadcasterId;
    this.lastSentConstraintsKey = null;
    this.earlyInboundCandidates.delete(broadcasterId);
    this.callbacks.onRemoteStreamChange(broadcasterId, null, false);
    this.callbacks.onStreamStatsChange(null);

    this.callbacks.sendSignal({
      type: 'watch-request',
      payload: {
        targetBroadcasterId: broadcasterId,
        viewerId: this.selfId,
      },
    });
  }

  stopWatching(notifyServer = true): void {
    const prevBroadcaster = this.watchingBroadcasterId;
    this.watchingBroadcasterId = null;
    this.lastSentConstraintsKey = null;
    this.stopStatsPolling();

    if (this.inboundSlot) {
      const pc = this.inboundSlot.pc;
      this.inboundSlot = null;
      pc.ontrack = null;
      pc.onicecandidate = null;
      pc.onconnectionstatechange = null;
      pc.close();
    }

    if (this.remoteStream) {
      this.remoteStream = null;
    }

    if (prevBroadcaster) {
      this.earlyInboundCandidates.delete(prevBroadcaster);
      if (notifyServer) {
        this.callbacks.sendSignal({
          type: 'stop-watching',
          payload: {
            targetBroadcasterId: prevBroadcaster,
            viewerId: this.selfId,
          },
        });
      }
    }

    this.callbacks.onRemoteStreamChange(null, null, false);
    this.callbacks.onStreamStatsChange(null);
  }

  updateViewerConstraints(visible: boolean, maxWidth?: number, maxHeight?: number): void {
    this.viewerConstraints = {
      visible,
      maxWidth: maxWidth ?? this.viewerConstraints.maxWidth,
      maxHeight: maxHeight ?? this.viewerConstraints.maxHeight,
    };
    this.sendViewerConstraintsIfNeeded();
  }

  private sendViewerConstraintsIfNeeded(): void {
    const broadcasterId = this.watchingBroadcasterId;
    if (!broadcasterId || !this.inboundSlot) {
      return;
    }
    const { visible, maxWidth, maxHeight } = this.viewerConstraints;
    const key = `${broadcasterId}|${visible ? 1 : 0}|${visible && maxWidth ? maxWidth : ''}|${visible && maxHeight ? maxHeight : ''}`;
    if (this.lastSentConstraintsKey === key) {
      return;
    }
    this.lastSentConstraintsKey = key;
    this.callbacks.sendSignal({
      type: 'viewer-constraints',
      payload: {
        targetBroadcasterId: broadcasterId,
        viewerId: this.selfId,
        visible,
        ...(visible && maxWidth && maxHeight ? { maxWidth, maxHeight } : {}),
      },
    });
  }

  handleBroadcasterStopped(broadcasterId: string): void {
    if (this.watchingBroadcasterId === broadcasterId) {
      this.stopWatching(false);
    }
  }

  async handleOffer(broadcasterId: string, sdp: SessionDescriptionPayload): Promise<void> {
    if (this.watchingBroadcasterId !== broadcasterId) {
      // Viewer already switched streams or stopped watching.
      return;
    }

    // Reuse the existing PeerConnection when the broadcaster renegotiates in-place
    // (e.g., adding an audio track mid-share without disconnecting viewers).
    const canReuseExisting =
      this.inboundSlot !== null &&
      this.inboundSlot.peerId === broadcasterId &&
      this.inboundSlot.pc.signalingState === 'stable' &&
      this.inboundSlot.pc.connectionState !== 'failed' &&
      this.inboundSlot.pc.connectionState !== 'closed';

    let slot: PeerConnectionSlot;
    let pc: RTCPeerConnection;

    if (canReuseExisting && this.inboundSlot) {
      slot = this.inboundSlot;
      pc = slot.pc;
    } else {
      if (this.inboundSlot) {
        this.inboundSlot.pc.close();
        this.inboundSlot = null;
      }

      pc = new RTCPeerConnection({ iceServers: this.iceServers });
      const early = this.earlyInboundCandidates.get(broadcasterId) ?? [];
      this.earlyInboundCandidates.delete(broadcasterId);

      slot = {
        peerId: broadcasterId,
        pc,
        pendingIceCandidates: early,
      };
      this.inboundSlot = slot;

      // Always assemble all incoming video + audio tracks into one unified MediaStream
      // so separate per-track streams can never overwrite each other.
      const assembledStream = new MediaStream();
      this.remoteStream = assembledStream;

      const notifyRemoteTracks = () => {
        if (this.inboundSlot !== slot) return;
        const hasAudio = assembledStream
          .getAudioTracks()
          .some((track) => track.readyState === 'live');
        this.callbacks.onRemoteStreamChange(broadcasterId, assembledStream, hasAudio);
      };

      pc.addEventListener('track', (event) => {
        if (this.inboundSlot !== slot) return;
        if (!assembledStream.getTracks().some((t) => t.id === event.track.id)) {
          assembledStream.addTrack(event.track);
        }
        event.track.addEventListener('ended', notifyRemoteTracks);
        notifyRemoteTracks();
      });

      pc.addEventListener('icecandidate', (event) => {
        if (!event.candidate || this.inboundSlot !== slot) {
          return;
        }
        this.callbacks.sendSignal({
          type: 'ice-candidate',
          payload: {
            targetId: broadcasterId,
            senderId: this.selfId,
            candidate: event.candidate.toJSON(),
            senderRole: 'viewer',
          },
        });
      });

      pc.addEventListener('connectionstatechange', () => {
        if (this.inboundSlot !== slot) return;
        if (pc.connectionState === 'failed') {
          this.callbacks.onError('Peer connection failed. Try watching the stream again.');
          this.stopWatching(true);
        } else if (pc.connectionState === 'closed') {
          this.stopWatching(false);
        }
      });
    }

    try {
      await pc.setRemoteDescription(new RTCSessionDescription(sdp));
      if (this.inboundSlot !== slot) return;
      await this.flushPendingIceCandidates(slot);

      const answer = await pc.createAnswer();
      if (this.inboundSlot !== slot || !answer.sdp) return;

      let finalAnswerSdp = enhanceOpusSdp(answer.sdp);
      try {
        await pc.setLocalDescription({ type: 'answer', sdp: finalAnswerSdp });
      } catch {
        // Fallback to unmodified answer if browser rejects fmtp augmentation.
        finalAnswerSdp = answer.sdp;
        await pc.setLocalDescription(answer);
      }

      if (this.inboundSlot !== slot) return;

      this.callbacks.sendSignal({
        type: 'webrtc-answer',
        payload: {
          targetId: broadcasterId,
          senderId: this.selfId,
          sdp: {
            type: 'answer',
            sdp: finalAnswerSdp,
          },
        },
      });

      this.sendViewerConstraintsIfNeeded();

      if (!canReuseExisting) {
        this.startStatsPolling(pc);
      }
    } catch (err) {
      this.stopWatching(true);
      const message = err instanceof Error ? err.message : 'Failed to negotiate WebRTC answer.';
      this.callbacks.onError(message);
    }
  }

  // ---------------------------------------------------------------------------
  // Shared ICE Candidate Handling
  // ---------------------------------------------------------------------------

  async handleIceCandidate(
    senderId: string,
    candidate: IceCandidatePayload,
    senderRole?: PeerRole,
  ): Promise<void> {
    if (
      this.nativeActive &&
      (senderRole === 'viewer' ||
        (senderRole === undefined && this.inboundSlot?.peerId !== senderId))
    ) {
      if (candidate.candidate) {
        try {
          await handleNativeIce(senderId, {
            candidate: candidate.candidate,
            sdpMid: candidate.sdpMid ?? '0',
            sdpMLineIndex: candidate.sdpMLineIndex ?? 0,
          });
        } catch {
          // Ignore benign candidate race conditions while closing
        }
      }
      return;
    }

    const slot = this.resolveSlotForIceCandidate(senderId, senderRole);

    if (!slot) {
      // Candidate arrived slightly before offer created the inbound slot.
      if (senderRole !== 'viewer' && this.watchingBroadcasterId === senderId) {
        const list = this.earlyInboundCandidates.get(senderId) ?? [];
        list.push(candidate);
        this.earlyInboundCandidates.set(senderId, list);
      }
      return;
    }

    if (!slot.pc.remoteDescription) {
      slot.pendingIceCandidates.push(candidate);
      return;
    }

    try {
      await slot.pc.addIceCandidate(new RTCIceCandidate(candidate));
    } catch {
      // Ignore benign candidate race conditions when peers are closing.
    }
  }

  private resolveSlotForIceCandidate(
    senderId: string,
    senderRole?: PeerRole,
  ): PeerConnectionSlot | null {
    if (senderRole === 'broadcaster') {
      return this.inboundSlot?.peerId === senderId ? this.inboundSlot : null;
    }
    if (senderRole === 'viewer') {
      return this.outboundSlots.get(senderId) ?? null;
    }
    // Fallback if a spec-only peer omits senderRole
    if (this.inboundSlot?.peerId === senderId) {
      return this.inboundSlot;
    }
    return this.outboundSlots.get(senderId) ?? null;
  }

  private async flushPendingIceCandidates(slot: PeerConnectionSlot): Promise<void> {
    const pending = slot.pendingIceCandidates.splice(0, slot.pendingIceCandidates.length);
    for (const candidate of pending) {
      try {
        await slot.pc.addIceCandidate(new RTCIceCandidate(candidate));
      } catch {
        // Ignore stale candidates
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Live Stream Stats Polling via RTCPeerConnection.getStats() (SRS FR-3.4)
  // ---------------------------------------------------------------------------

  private startStatsPolling(pc: RTCPeerConnection): void {
    this.stopStatsPolling();
    this.lastEmittedStreamStats = null;
    this.lastVideoBytes = 0;
    this.lastVideoTimestamp = 0;
    this.lastAudioBytes = 0;
    this.lastAudioTimestamp = 0;

    const poll = async () => {
      if (this.inboundSlot?.pc !== pc) {
        this.stopStatsPolling();
        return;
      }
      if (typeof document !== 'undefined' && document.hidden) {
        return;
      }

      try {
        const report = await pc.getStats();
        let width = 0;
        let height = 0;
        let fps = 0;
        let videoBytesReceived = 0;
        let videoTimestamp = 0;
        let audioBytesReceived = 0;
        let audioTimestamp = 0;
        let audioPacketsReceived = 0;
        let rttMs: number | null = null;

        report.forEach((stat) => {
          if (stat.type === 'inbound-rtp' && stat.kind === 'video') {
            width = typeof stat.frameWidth === 'number' ? stat.frameWidth : width;
            height = typeof stat.frameHeight === 'number' ? stat.frameHeight : height;
            fps = typeof stat.framesPerSecond === 'number' ? Math.round(stat.framesPerSecond) : fps;
            videoBytesReceived = typeof stat.bytesReceived === 'number' ? stat.bytesReceived : 0;
            videoTimestamp = stat.timestamp;
          } else if (stat.type === 'inbound-rtp' && stat.kind === 'audio') {
            audioBytesReceived = typeof stat.bytesReceived === 'number' ? stat.bytesReceived : 0;
            audioPacketsReceived =
              typeof stat.packetsReceived === 'number' ? stat.packetsReceived : 0;
            audioTimestamp = stat.timestamp;
          } else if (
            stat.type === 'candidate-pair' &&
            stat.state === 'succeeded' &&
            typeof stat.currentRoundTripTime === 'number'
          ) {
            rttMs = Math.round(stat.currentRoundTripTime * 1000);
          }
        });

        let bitrateKbps = 0;
        if (this.lastVideoTimestamp > 0 && videoTimestamp > this.lastVideoTimestamp) {
          const deltaBytes = Math.max(0, videoBytesReceived - this.lastVideoBytes);
          const deltaSeconds = (videoTimestamp - this.lastVideoTimestamp) / 1000;
          if (deltaSeconds > 0) {
            bitrateKbps = Math.round((deltaBytes * 8) / deltaSeconds / 1000);
          }
        }
        this.lastVideoBytes = videoBytesReceived;
        this.lastVideoTimestamp = videoTimestamp;

        let audioBitrateKbps = 0;
        if (this.lastAudioTimestamp > 0 && audioTimestamp > this.lastAudioTimestamp) {
          const deltaBytes = Math.max(0, audioBytesReceived - this.lastAudioBytes);
          const deltaSeconds = (audioTimestamp - this.lastAudioTimestamp) / 1000;
          if (deltaSeconds > 0) {
            audioBitrateKbps = Math.round((deltaBytes * 8) / deltaSeconds / 1000);
          }
        }
        this.lastAudioBytes = audioBytesReceived;
        this.lastAudioTimestamp = audioTimestamp;

        const hasAudioTrack = Boolean(
          this.remoteStream?.getAudioTracks().some((track) => track.readyState === 'live'),
        );

        const nextStats: StreamStats = {
          width,
          height,
          fps,
          bitrateKbps,
          hasAudioTrack,
          audioBitrateKbps,
          audioPacketsReceived,
          rttMs,
          connectionState: pc.connectionState,
        };

        if (!streamStatsEqual(this.lastEmittedStreamStats, nextStats)) {
          this.lastEmittedStreamStats = nextStats;
          this.callbacks.onStreamStatsChange(nextStats);
        }
      } catch {
        // Ignore transient stats errors while tearing down
      }
    };

    const scheduleTimer = () => {
      if (this.statsTimer !== null) {
        window.clearInterval(this.statsTimer);
        this.statsTimer = null;
      }
      if (this.inboundSlot?.pc !== pc) return;
      if (typeof document !== 'undefined' && document.hidden) return;
      this.statsTimer = window.setInterval(() => void poll(), 2000);
    };

    const handleVisibility = () => {
      if (this.inboundSlot?.pc !== pc) return;
      if (document.hidden) {
        if (this.statsTimer !== null) {
          window.clearInterval(this.statsTimer);
          this.statsTimer = null;
        }
      } else {
        // Reset byte/timestamp baselines so bitrate delta is not distorted across hidden time.
        this.lastVideoBytes = 0;
        this.lastVideoTimestamp = 0;
        this.lastAudioBytes = 0;
        this.lastAudioTimestamp = 0;
        void poll();
        scheduleTimer();
      }
    };

    if (typeof document !== 'undefined') {
      this.statsVisibilityHandler = handleVisibility;
      document.addEventListener('visibilitychange', handleVisibility);
    }

    void poll();
    scheduleTimer();
  }

  private stopStatsPolling(): void {
    if (this.statsTimer !== null) {
      window.clearInterval(this.statsTimer);
      this.statsTimer = null;
    }
    if (this.statsVisibilityHandler && typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', this.statsVisibilityHandler);
      this.statsVisibilityHandler = null;
    }
    this.lastEmittedStreamStats = null;
    this.lastVideoBytes = 0;
    this.lastVideoTimestamp = 0;
    this.lastAudioBytes = 0;
    this.lastAudioTimestamp = 0;
  }

  destroy(): void {
    this.stopSharing(false);
    this.stopWatching(false);
    this.earlyInboundCandidates.clear();
  }
}
