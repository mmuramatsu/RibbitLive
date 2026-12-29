import { useCallback, useEffect, useState } from 'react';
import {
  CAPTURE_PRESETS,
  ROOM_LIMITS,
  type BannedParticipant,
  type CapturePreset,
  type RoomParticipant,
} from '@ribbitlive/shared';
import {
  isNativeAudioAvailable,
  listAudioApps,
  type AudioAppInfo,
  type DesktopAudioChoice,
} from '../services/nativeAudio';
import {
  NATIVE_BITRATE_OPTIONS,
  NATIVE_QUALITY_PRESETS,
  type NativeBroadcastStats,
  type NativeCodecChoice,
  type NativeQualityOptions,
  type NativeQualityPresetId,
} from '../services/nativeBroadcaster';
import { resolvePublicWebOrigin, type ConnectionState } from '../services/signalingClient';
import type { CaptureSurface, NativeShareRequest } from '../services/webrtcManager';
import { DesktopDownloadButton } from './DesktopDownloadButton';
import { ParticipantModerationMenu } from './ParticipantModerationMenu';
import { SourcePicker, type SourcePickerSelection } from './SourcePicker';

const LEGACY_CAPTURE_STORAGE_KEY = 'ribbitlive.useLegacyCapture';

interface RoomSidebarProps {
  roomId: string;
  selfId: string;
  isOwner: boolean;
  connectionState: ConnectionState;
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
  onStartSharing: (presetId: CapturePreset['id'], audioChoice?: DesktopAudioChoice) => Promise<void>;
  onStartNativeSharing: (request: NativeShareRequest) => Promise<boolean>;
  onChangeSource: (presetId: CapturePreset['id'], audioChoice?: DesktopAudioChoice) => Promise<void>;
  onChangeNativeSource: (request: NativeShareRequest) => Promise<boolean>;
  onUpdateNativeQuality: (options: NativeQualityOptions) => Promise<void>;
  onSwitchDesktopAudioSource: (audioChoice: DesktopAudioChoice) => Promise<boolean>;
  onStopSharing: () => void;
  onWatchBroadcaster: (broadcasterId: string) => void;
  onStopWatching: () => void;
  onKickUser: (targetUserId: string) => void;
  onBanUser: (targetUserId: string) => void;
  onUnbanUser: (banId: string) => void;
  onLeaveRoom: () => void;
}

function getNoAudioHint(surface: CaptureSurface | null, isDesktop: boolean): string {
  if (isDesktop) {
    return 'Audio sharing is off (or unavailable). Pick an app or "Auto" under Audio Source to enable audio live without disconnecting viewers.';
  }
  const isFirefox =
    typeof navigator !== 'undefined' &&
    /firefox/i.test(navigator.userAgent) &&
    !/seamonkey/i.test(navigator.userAgent);

  if (isFirefox) {
    return 'Firefox does not support system or tab audio capture in getDisplayMedia() on Windows. Use Chrome or Edge to share audio.';
  }
  if (surface === 'window') {
    return 'You shared an application window without audio. Most browsers cannot capture audio from an individual window (or default system audio OFF). To include VLC/app audio, click Change Source, choose "Entire Screen", and toggle "Also share system audio" ON.';
  }
  if (surface === 'monitor') {
    return 'You shared Entire Screen without audio. Click Change Source, pick your screen, and turn ON the "Also share system audio" switch at the bottom of the browser prompt.';
  }
  if (surface === 'browser') {
    return 'You shared a browser tab without audio. Click Change Source and ensure "Also share tab audio" is toggled ON in the browser prompt.';
  }
  return 'No audio track was captured by the browser. Click Change Source and toggle "Also share tab/system audio" ON (or use Entire Screen / Browser Tab).';
}

function formatAppOptionLabel(app: AudioAppInfo): string {
  const prefix = app.isPlaying ? '🔊 ' : app.hasAudioSession ? '• ' : '';
  const cleanTitle = app.title.trim();
  if (!cleanTitle || cleanTitle.toLowerCase() === app.name.toLowerCase()) {
    return `${prefix}${app.name}`;
  }
  const shortTitle = cleanTitle.length > 36 ? `${cleanTitle.slice(0, 35)}…` : cleanTitle;
  return `${prefix}${app.name} — ${shortTitle}`;
}

function formatBitrateKbps(kbps: number): string {
  if (kbps >= 1000) {
    return `${(kbps / 1000).toFixed(1)} Mbps`;
  }
  return `${kbps} kbps`;
}

function readInitialLegacyPref(): boolean {
  try {
    return window.localStorage.getItem(LEGACY_CAPTURE_STORAGE_KEY) === 'true';
  } catch {
    return false;
  }
}

export function RoomSidebar({
  roomId,
  selfId,
  isOwner,
  connectionState,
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
  onStartSharing,
  onStartNativeSharing,
  onChangeSource,
  onChangeNativeSource,
  onUpdateNativeQuality,
  onSwitchDesktopAudioSource,
  onStopSharing,
  onWatchBroadcaster,
  onStopWatching,
  onKickUser,
  onBanUser,
  onUnbanUser,
  onLeaveRoom,
}: RoomSidebarProps) {
  const [legacyPresetId, setLegacyPresetId] = useState<CapturePreset['id']>('1080p30');
  const [nativePresetId, setNativePresetId] = useState<NativeQualityPresetId>('1080p60');
  const [nativeBitrateKbps, setNativeBitrateKbps] = useState<number>(6000);
  const [nativeCodec, setNativeCodec] = useState<NativeCodecChoice>('auto');
  const [useLegacyCapture, setUseLegacyCapture] = useState<boolean>(readInitialLegacyPref);
  const [pickerMode, setPickerMode] = useState<'start' | 'change' | null>(null);

  const [audioSourceValue, setAudioSourceValue] = useState<string>('auto');
  const [audioApps, setAudioApps] = useState<AudioAppInfo[]>([]);
  const [isRefreshingApps, setIsRefreshingApps] = useState(false);
  const [copied, setCopied] = useState(false);
  const [openMenuUserId, setOpenMenuUserId] = useState<string | null>(null);
  const closeModerationMenu = useCallback(() => setOpenMenuUserId(null), []);
  const isDesktop = isNativeAudioAvailable();
  const useNativeMode = nativeBroadcasterAvailable && !useLegacyCapture;

  const refreshApps = useCallback(async () => {
    if (!isDesktop) return;
    setIsRefreshingApps(true);
    try {
      const apps = await listAudioApps();
      setAudioApps(apps);
    } catch {
      // Ignore transient enumeration errors
    } finally {
      setIsRefreshingApps(false);
    }
  }, [isDesktop]);

  useEffect(() => {
    if (isDesktop) {
      void refreshApps();
    }
  }, [isDesktop, refreshApps]);

  const toggleLegacyCapture = (nextLegacy: boolean) => {
    setUseLegacyCapture(nextLegacy);
    try {
      window.localStorage.setItem(LEGACY_CAPTURE_STORAGE_KEY, String(nextLegacy));
    } catch {
      // Ignore storage failures
    }
  };

  const parseAudioChoice = useCallback(
    (value: string): DesktopAudioChoice => {
      if (value === 'all') return { kind: 'all' };
      if (value === 'off') return { kind: 'off' };
      if (value.startsWith('pid:')) {
        const pid = Number(value.slice(4));
        if (Number.isFinite(pid) && pid > 0) {
          const match = audioApps.find((a) => a.pid === pid);
          return { kind: 'app', pid, label: match?.name ?? `PID ${pid}` };
        }
      }
      return { kind: 'auto' };
    },
    [audioApps],
  );

  const handleAudioSourceChange = async (nextValue: string) => {
    setAudioSourceValue(nextValue);
    if (isSharing && isDesktop) {
      const choice = parseAudioChoice(nextValue);
      await onSwitchDesktopAudioSource(choice);
    }
  };

  const handleNativePresetChange = async (nextPresetId: NativeQualityPresetId) => {
    setNativePresetId(nextPresetId);
    if (isNativeBroadcasting) {
      const p = NATIVE_QUALITY_PRESETS[nextPresetId];
      await onUpdateNativeQuality({
        maxWidth: p.maxWidth,
        maxHeight: p.maxHeight,
        maxFps: p.maxFps,
        contentHint: p.contentHint,
      });
    }
  };

  const handleNativeBitrateChange = async (nextKbps: number) => {
    setNativeBitrateKbps(nextKbps);
    if (isNativeBroadcasting) {
      await onUpdateNativeQuality({ bitrateKbps: nextKbps });
    }
  };

  const handlePickerSelect = async (selection: SourcePickerSelection) => {
    setNativePresetId(selection.presetId);
    setNativeBitrateKbps(selection.bitrateKbps);
    setNativeCodec(selection.codec);
    setAudioSourceValue(selection.audioSourceValue);

    const request: NativeShareRequest = {
      sourceId: selection.source.id,
      presetId: selection.presetId,
      bitrateKbps: selection.bitrateKbps,
      codec: selection.codec,
      audioChoice: selection.audioChoice,
      fallbackToBrowserOnFailure: pickerMode === 'start',
    };

    const mode = pickerMode;
    setPickerMode(null);

    const ok =
      mode === 'change'
        ? await onChangeNativeSource(request)
        : await onStartNativeSharing(request);
    if (!ok && mode === 'change') {
      // Existing broadcast remains active; error toast explains what happened.
    }
  };

  const handleCopyInvite = async () => {
    const inviteUrl = `${resolvePublicWebOrigin()}/room/${encodeURIComponent(roomId)}`;
    try {
      await navigator.clipboard.writeText(inviteUrl);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    } catch {
      window.prompt('Copy room invite link:', inviteUrl);
    }
  };

  const renderDesktopAudioPicker = () => {
    if (!isDesktop) return null;
    const selectedPid = audioSourceValue.startsWith('pid:') ? Number(audioSourceValue.slice(4)) : null;
    const hasSelectedApp = selectedPid !== null && audioApps.some((a) => a.pid === selectedPid);

    return (
      <div className="audio-source-picker">
        <div className="audio-source-header">
          <label htmlFor="desktop-audio-source">Audio Source</label>
          <button
            type="button"
            className="btn btn-ghost btn-xs"
            onClick={() => void refreshApps()}
            disabled={isRefreshingApps}
            title="Refresh running apps"
          >
            {isRefreshingApps ? '...' : 'Refresh'}
          </button>
        </div>
        <select
          id="desktop-audio-source"
          value={audioSourceValue}
          onFocus={() => void refreshApps()}
          onChange={(e) => void handleAudioSourceChange(e.target.value)}
        >
          <option value="auto">Auto (shared window only, else all)</option>
          <option value="all">All system audio (except Ribbit Live)</option>
          <option value="off">Off (video only)</option>
          {selectedPid !== null && !hasSelectedApp && (
            <option value={audioSourceValue}>App (PID {selectedPid})</option>
          )}
          {audioApps.length > 0 && (
            <optgroup label="Specific App Only (excludes Discord / other)">
              {audioApps.map((app) => (
                <option key={app.pid} value={`pid:${app.pid}`}>
                  {formatAppOptionLabel(app)}
                </option>
              ))}
            </optgroup>
          )}
        </select>
      </div>
    );
  };

  const renderNativeBroadcastStats = () => {
    if (!isNativeBroadcasting || !broadcastStats) return null;
    const primaryViewer =
      broadcastStats.viewers.find((v) => v.state === 'connected' && v.tier === 'full') ??
      broadcastStats.viewers.find((v) => v.state === 'connected') ??
      broadcastStats.viewers[0] ??
      null;
    const width = primaryViewer?.width || broadcastStats.captureWidth;
    const height = primaryViewer?.height || broadcastStats.captureHeight;
    const fps = primaryViewer ? Math.round(primaryViewer.fps) : Math.round(broadcastStats.captureFps);
    const enc = broadcastStats.encoderImplementation;
    const isStandby = broadcastStats.viewerCount === 0;
    const allViewersHidden =
      broadcastStats.viewerCount > 0 && broadcastStats.activeVideoViewers === 0;

    const activeEncoders = broadcastStats.viewers.filter(
      (v) => v.state === 'connected' && v.encoderImplementation.length > 0,
    );
    const hwViewers = activeEncoders.filter((v) => v.isHardwareEncoder);
    const swViewers = activeEncoders.filter((v) => !v.isHardwareEncoder);
    const hasMixedHwSw =
      !broadcastStats.hwSingleEncode && hwViewers.length > 0 && swViewers.length > 0;
    const cpuLimitedSw = broadcastStats.hwSingleEncode
      ? []
      : swViewers.filter((v) => v.qualityLimitation === 'cpu');

    const hwTierSuffix =
      broadcastStats.hwSingleEncode && broadcastStats.activeHwTiers > 1
        ? ` (HW · ${broadcastStats.activeHwTiers} tiers)`
        : broadcastStats.isHardwareEncoder
          ? ' (HW)'
          : '';
    const encoderBadge = enc
      ? ` · ${enc}${hasMixedHwSw ? ' (HW+SW)' : hwTierSuffix}`
      : '';

    return (
      <>
        <div className="native-stats-box" title="Native Rust capture & WebRTC encoder stats">
          {activeSourceTitle && (
            <div className="native-source-line" title={activeSourceTitle}>
              Source: <strong>{activeSourceTitle}</strong>
            </div>
          )}
          <div className="native-stats-metrics">
            {width > 0 && height > 0 ? `${width}×${height}` : 'Capturing'}
            {isStandby
              ? ' · Standby'
              : allViewersHidden
                ? ' · Paused (hidden)'
                : ` · ${fps} fps`}
            {broadcastStats.totalBitrateKbps > 0
              ? ` · ${formatBitrateKbps(broadcastStats.totalBitrateKbps)}`
              : ''}
            {encoderBadge}
            {primaryViewer?.rttMs != null ? ` · ${primaryViewer.rttMs} ms` : ''}
          </div>
        </div>
        {hasMixedHwSw ? (
          <p className="mesh-warning">
            GPU encode session limit reached: {swViewers.length} of {activeEncoders.length}{' '}
            viewers fell back to software encoding. Lowering FPS or resolution reduces CPU usage.
          </p>
        ) : cpuLimitedSw.length > 0 ? (
          <p className="mesh-warning">
            CPU-limited software encoding ({cpuLimitedSw[0]?.encoderImplementation || 'SW'}).
            Consider switching to 30 fps or 1080p.
          </p>
        ) : null}
      </>
    );
  };

  return (
    <>
      <aside className="room-sidebar" aria-label="Room Sidebar">
        {/* Header: Room ID + Copy Invite Link (SRS Section 6) */}
        <header className="sidebar-header">
          <div className="sidebar-room-meta">
            <div className="room-title-row">
              <span className={`conn-dot conn-${connectionState}`} title={`Signaling: ${connectionState}`} />
              <h2 className="room-id-heading" title={roomId}>
                {roomId}
              </h2>
            </div>
            <div className="sidebar-header-actions">
              <DesktopDownloadButton variant="sidebar" />
              <button
                type="button"
                className="btn btn-ghost btn-xs"
                onClick={onLeaveRoom}
                title="Leave room"
              >
                Leave
              </button>
            </div>
          </div>

          <button
            type="button"
            className="btn btn-secondary btn-full btn-sm"
            onClick={() => void handleCopyInvite()}
          >
            {copied ? 'Invite Link Copied!' : 'Copy Invite Link'}
          </button>
        </header>

        {/* Action Controls: Share Screen / Stop Sharing (SRS Section 6 & NFR-1.2) */}
        <section className="sidebar-actions">
          {!isSharing ? (
            <>
              <button
                type="button"
                className="btn btn-primary btn-full"
                disabled={connectionState !== 'open'}
                onClick={() => {
                  if (useNativeMode) {
                    setPickerMode('start');
                  } else {
                    void onStartSharing(legacyPresetId, parseAudioChoice(audioSourceValue));
                  }
                }}
              >
                Share Screen
              </button>

              {useNativeMode ? (
                <>
                  <label className="preset-picker">
                    <span>Quality Preset</span>
                    <select
                      value={nativePresetId}
                      onChange={(e) => setNativePresetId(e.target.value as NativeQualityPresetId)}
                    >
                      {Object.values(NATIVE_QUALITY_PRESETS).map((preset) => (
                        <option key={preset.id} value={preset.id}>
                          {preset.label}
                        </option>
                      ))}
                    </select>
                  </label>

                  <label className="preset-picker">
                    <span>Max Bitrate</span>
                    <select
                      value={nativeBitrateKbps}
                      onChange={(e) => setNativeBitrateKbps(Number(e.target.value))}
                    >
                      {NATIVE_BITRATE_OPTIONS.map((opt) => (
                        <option key={opt.kbps} value={opt.kbps}>
                          {opt.label}
                        </option>
                      ))}
                    </select>
                  </label>
                </>
              ) : (
                <label className="preset-picker">
                  <span>Capture Target</span>
                  <select
                    value={legacyPresetId}
                    onChange={(e) => setLegacyPresetId(e.target.value as CapturePreset['id'])}
                  >
                    {Object.values(CAPTURE_PRESETS).map((preset) => (
                      <option key={preset.id} value={preset.id}>
                        {preset.label}
                      </option>
                    ))}
                  </select>
                </label>
              )}

              {renderDesktopAudioPicker()}

              {nativeBroadcasterAvailable && (
                <label
                  className="legacy-toggle"
                  title="Switch between native borderless Windows capture (no popup) and WebView2 getDisplayMedia()"
                >
                  <input
                    type="checkbox"
                    checked={useLegacyCapture}
                    onChange={(e) => toggleLegacyCapture(e.target.checked)}
                  />
                  <span>Use browser capture (legacy)</span>
                </label>
              )}
            </>
          ) : (
            <div className="sharing-active-box">
              <div className="sharing-action-row">
                <button
                  type="button"
                  className="btn btn-secondary btn-full"
                  onClick={() => {
                    if (isNativeBroadcasting) {
                      setPickerMode('change');
                    } else {
                      void onChangeSource(legacyPresetId, parseAudioChoice(audioSourceValue));
                    }
                  }}
                  title="Switch screen or window without disconnecting viewers"
                >
                  Change Screen
                </button>
                <button
                  type="button"
                  className="btn btn-danger btn-full"
                  onClick={onStopSharing}
                >
                  Stop Sharing
                </button>
              </div>
              <div className="sharing-meta">
                <span className="live-dot" aria-hidden="true" />
                <span>
                  {isNativeBroadcasting ? 'Native Live' : 'Broadcasting'} · {activeViewerCount}{' '}
                  {activeViewerCount === 1 ? 'viewer' : 'viewers'}
                </span>
                {hasLocalAudio && (
                  <span className="audio-pill" title={localAudioLabel ?? 'Audio active'}>
                    {localAudioLabel ? `Audio: ${localAudioLabel}` : 'Audio ON'}
                  </span>
                )}
              </div>

              {renderNativeBroadcastStats()}

              {isNativeBroadcasting ? (
                <>
                  <label className="preset-picker">
                    <span>Quality Preset</span>
                    <select
                      value={nativePresetId}
                      onChange={(e) =>
                        void handleNativePresetChange(e.target.value as NativeQualityPresetId)
                      }
                    >
                      {Object.values(NATIVE_QUALITY_PRESETS).map((preset) => (
                        <option key={preset.id} value={preset.id}>
                          {preset.label}
                        </option>
                      ))}
                    </select>
                  </label>

                  <label className="preset-picker">
                    <span>Max Bitrate</span>
                    <select
                      value={nativeBitrateKbps}
                      onChange={(e) => void handleNativeBitrateChange(Number(e.target.value))}
                    >
                      {NATIVE_BITRATE_OPTIONS.map((opt) => (
                        <option key={opt.kbps} value={opt.kbps}>
                          {opt.label}
                        </option>
                      ))}
                    </select>
                  </label>
                </>
              ) : (
                <label className="preset-picker">
                  <span>Capture Target</span>
                  <select
                    value={legacyPresetId}
                    onChange={(e) => setLegacyPresetId(e.target.value as CapturePreset['id'])}
                  >
                    {Object.values(CAPTURE_PRESETS).map((preset) => (
                      <option key={preset.id} value={preset.id}>
                        {preset.label}
                      </option>
                    ))}
                  </select>
                </label>
              )}

              {renderDesktopAudioPicker()}

              {!hasLocalAudio && (
                <div className="mesh-warning">
                  <p style={{ margin: '0 0 0.5rem' }}>{getNoAudioHint(captureSurface, isDesktop)}</p>
                  {!isDesktop && (
                    <button
                      type="button"
                      className="btn btn-secondary btn-xs"
                      onClick={() =>
                        void onChangeSource(legacyPresetId, parseAudioChoice(audioSourceValue))
                      }
                    >
                      Change Source
                    </button>
                  )}
                </div>
              )}
              {activeViewerCount > ROOM_LIMITS.recommendedMaxViewersPerBroadcaster && (
                <p className="mesh-warning">
                  P2P mesh uploads separately per viewer; &gt;
                  {ROOM_LIMITS.recommendedMaxViewersPerBroadcaster} viewers may saturate upload
                  bandwidth.
                </p>
              )}
            </div>
          )}
        </section>

        {/* Participant List (SRS Section 6 & FR-1.2) */}
        <section className="sidebar-roster">
          <div className="roster-header">
            <span>Participants</span>
            <span className="roster-count">{participants.length}</span>
          </div>

          <ul className="roster-list">
            {participants.map((participant) => {
              const isSelf = participant.id === selfId;
              const isWatchingThis = watchingBroadcasterId === participant.id;

              return (
                <li key={participant.id} className="roster-item">
                  <div className="roster-user">
                    <span className="avatar" aria-hidden="true">
                      {participant.name.charAt(0).toUpperCase()}
                    </span>
                    <div className="roster-user-info">
                      <span className="roster-name">
                        {participant.name}
                        {isSelf && <span className="self-tag"> (You)</span>}
                      </span>
                      <span className="roster-status">
                        {participant.isOwner && (
                          <span className="owner-badge" title="Room Owner">
                            OWNER
                          </span>
                        )}
                        {participant.isSharing ? (
                          <span className="live-badge">LIVE</span>
                        ) : (
                          <span className="idle-label">Idle</span>
                        )}
                      </span>
                    </div>
                  </div>

                  <div className="roster-actions">
                    {participant.isSharing && !isSelf && (
                      <button
                        type="button"
                        className={`btn btn-sm ${isWatchingThis ? 'btn-secondary' : 'btn-watch'}`}
                        onClick={() =>
                          isWatchingThis
                            ? onStopWatching()
                            : onWatchBroadcaster(participant.id)
                        }
                      >
                        {isWatchingThis ? 'Watching' : 'Watch'}
                      </button>
                    )}

                    {isOwner && !isSelf && (
                      <ParticipantModerationMenu
                        participantName={participant.name}
                        isOpen={openMenuUserId === participant.id}
                        onToggle={() =>
                          setOpenMenuUserId((cur) =>
                            cur === participant.id ? null : participant.id,
                          )
                        }
                        onClose={closeModerationMenu}
                        onKick={() => onKickUser(participant.id)}
                        onBan={() => onBanUser(participant.id)}
                      />
                    )}
                  </div>
                </li>
              );
            })}
          </ul>

          {isOwner && bannedUsers.length > 0 && (
            <div className="banned-section">
              <div className="roster-header banned-header">
                <span>Banned</span>
                <span className="roster-count">{bannedUsers.length}</span>
              </div>
              <ul className="banned-list">
                {bannedUsers.map((banned) => (
                  <li key={banned.banId} className="banned-item">
                    <span className="banned-name" title={banned.name}>
                      {banned.name}
                    </span>
                    <button
                      type="button"
                      className="btn btn-secondary btn-xs"
                      onClick={() => onUnbanUser(banned.banId)}
                      title={`Unban ${banned.name}`}
                    >
                      Unban
                    </button>
                  </li>
                ))}
              </ul>
            </div>
          )}
        </section>
      </aside>

      <SourcePicker
        isOpen={pickerMode !== null}
        mode={pickerMode ?? 'start'}
        currentSourceId={activeSourceId}
        initialPresetId={nativePresetId}
        initialBitrateKbps={nativeBitrateKbps}
        initialCodec={nativeCodec}
        initialAudioSourceValue={audioSourceValue}
        audioApps={audioApps}
        onRefreshAudioApps={refreshApps}
        onSelect={handlePickerSelect}
        onCancel={() => setPickerMode(null)}
        onUseLegacyPicker={() => {
          setPickerMode(null);
          void onStartSharing(legacyPresetId, parseAudioChoice(audioSourceValue));
        }}
      />
    </>
  );
}
