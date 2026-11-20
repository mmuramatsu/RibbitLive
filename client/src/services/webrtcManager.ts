import {
  CAPTURE_PRESETS,
  DEFAULT_ICE_SERVERS,
  type CapturePreset,
  type ClientToServerMessage,
  type IceCandidatePayload,
  type PeerRole,
  type SessionDescriptionPayload,
} from '@ssp/shared';
import {
  isNativeAudioAvailable,
  prepareNativeAudioContext,
  resolveCaptureTarget,
  startNativeSystemAudio,
  type DesktopAudioChoice,
  type NativeAudioCapture,
  type NativeAudioMode,
} from './nativeAudio';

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

export interface WebRTCManagerCallbacks {
  sendSignal: (message: ClientToServerMessage) => void;
  onSharingChange: (
    isSharing: boolean,
    activeViewerCount: number,
    hasAudio: boolean,
    captureSurface: CaptureSurface | null,
    localAudioLabel: string | null,
  ) => void;
  onRemoteStreamChange: (
    broadcasterId: string | null,
    stream: MediaStream | null,
    hasAudio: boolean,
  ) => void;
  onStreamStatsChange: (stats: StreamStats | null) => void;
  onError: (message: string) => void;
}

interface PeerConnectionSlot {
  peerId: string;
  pc: RTCPeerConnection;
  pendingIceCandidates: IceCandidatePayload[];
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
  private readonly iceServers: RTCIceServer[];
  private selfId = '';

  // Broadcaster state
  private localStream: MediaStream | null = null;
  private activeVideoTrack: MediaStreamTrack | null = null;
  private nativeAudio: NativeAudioCapture | null = null;
  private localAudioLabel: string | null = null;
  private lastVideoTrackLabel = '';
  private captureSurface: CaptureSurface | null = null;
  private readonly outboundSlots = new Map<string, PeerConnectionSlot>();

  // Viewer state
  private watchingBroadcasterId: string | null = null;
  private inboundSlot: PeerConnectionSlot | null = null;
  private remoteStream: MediaStream | null = null;
  private earlyInboundCandidates = new Map<string, IceCandidatePayload[]>();
  private statsTimer: number | null = null;
  private lastVideoBytes = 0;
  private lastVideoTimestamp = 0;
  private lastAudioBytes = 0;
  private lastAudioTimestamp = 0;

  constructor(callbacks: WebRTCManagerCallbacks) {
    this.callbacks = callbacks;
    this.iceServers = buildIceServers();
  }

  setSelfId(id: string): void {
    this.selfId = id;
  }

  isSharing(): boolean {
    return this.localStream !== null;
  }

  hasLocalAudio(): boolean {
    return Boolean(
      this.localStream
        ?.getAudioTracks()
        .some((track) => track.readyState === 'live' && track.enabled),
    );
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
      console.warn(`[SSP] Failed to renegotiate outbound peer ${viewerId}:`, err);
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
            console.warn(`[SSP] replaceTrack(audio) failed for viewer ${viewerId}:`, err);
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
          console.error('[SSP] getDisplayMedia fallback failed:', fallbackErr);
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
        console.warn('[SSP] System audio capture failed, retrying video-only:', err);
        try {
          stream = await navigator.mediaDevices.getDisplayMedia({
            video: videoConstraints,
            audio: false,
          });
        } catch (retryErr) {
          if (retryErr instanceof DOMException && retryErr.name === 'NotAllowedError') {
            return null;
          }
          console.error('[SSP] Video-only getDisplayMedia retry failed:', retryErr);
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
        console.error('[SSP] getDisplayMedia failed:', err);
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
    // process tree (excludes Discord/other apps) or all system audio except SSP.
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
          `[SSP] Native audio started (${nativeCapture.mode}, targetPid=${nativeCapture.targetPid ?? 'all'})`,
        );
      } catch (err) {
        console.warn('[SSP] Native audio capture failed, sharing video-only:', err);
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
            console.warn(`[SSP] replaceTrack(video) failed for viewer ${viewerId}:`, err);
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
          console.warn('[SSP] Failed to start native audio during Change Source:', err);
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
    const slot = this.outboundSlots.get(viewerId);
    if (!slot) {
      return;
    }

    try {
      await slot.pc.setRemoteDescription(new RTCSessionDescription(sdp));
      await this.flushPendingIceCandidates(slot);
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to apply SDP answer.';
      this.callbacks.onError(message);
    }
  }

  handleStopWatching(viewerId: string): void {
    if (this.outboundSlots.has(viewerId)) {
      this.closeOutboundConnection(viewerId);
      this.notifySharingState();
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
      this.localStream !== null,
      this.outboundSlots.size,
      this.hasLocalAudio(),
      this.captureSurface,
      this.localAudioLabel,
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
    this.lastVideoBytes = 0;
    this.lastVideoTimestamp = 0;
    this.lastAudioBytes = 0;
    this.lastAudioTimestamp = 0;

    const poll = async () => {
      if (this.inboundSlot?.pc !== pc) {
        this.stopStatsPolling();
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

        this.callbacks.onStreamStatsChange({
          width,
          height,
          fps,
          bitrateKbps,
          hasAudioTrack,
          audioBitrateKbps,
          audioPacketsReceived,
          rttMs,
          connectionState: pc.connectionState,
        });
      } catch {
        // Ignore transient stats errors while tearing down
      }
    };

    void poll();
    this.statsTimer = window.setInterval(() => void poll(), 1000);
  }

  private stopStatsPolling(): void {
    if (this.statsTimer !== null) {
      window.clearInterval(this.statsTimer);
      this.statsTimer = null;
    }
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
