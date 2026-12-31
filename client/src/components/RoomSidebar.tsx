import { useCallback, useEffect, useState } from 'react';
import {
  CAPTURE_PRESETS,
  ROOM_LIMITS,
  type BannedParticipant,
  type CapturePreset,
  type RoomParticipant,
} from '@ribbitlive/shared';
import { useI18n, type Messages } from '../i18n/LanguageContext';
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

function getNoAudioHint(
  surface: CaptureSurface | null,
  isDesktop: boolean,
  hints: Messages['sidebar']['noAudioHint'],
): string {
  if (isDesktop) {
    return hints.desktop;
  }
  const isFirefox =
    typeof navigator !== 'undefined' &&
    /firefox/i.test(navigator.userAgent) &&
    !/seamonkey/i.test(navigator.userAgent);

  if (isFirefox) {
    return hints.firefox;
  }
  if (surface === 'window') {
    return hints.window;
  }
  if (surface === 'monitor') {
    return hints.monitor;
  }
  if (surface === 'browser') {
    return hints.browser;
  }
  return hints.default;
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
  const { t } = useI18n();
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
      window.prompt(t.sidebar.copyInvitePrompt, inviteUrl);
    }
  };

  const renderDesktopAudioPicker = () => {
    if (!isDesktop) return null;
    const selectedPid = audioSourceValue.startsWith('pid:') ? Number(audioSourceValue.slice(4)) : null;
    const hasSelectedApp = selectedPid !== null && audioApps.some((a) => a.pid === selectedPid);

    return (
      <div className="audio-source-picker">
        <div className="audio-source-header">
          <label htmlFor="desktop-audio-source">{t.sidebar.audioSource}</label>
          <button
            type="button"
            className="btn btn-ghost btn-xs"
            onClick={() => void refreshApps()}
            disabled={isRefreshingApps}
            title={t.sidebar.refreshAppsTitle}
          >
            {isRefreshingApps ? '...' : t.common.refresh}
          </button>
        </div>
        <select
          id="desktop-audio-source"
          value={audioSourceValue}
          onFocus={() => void refreshApps()}
          onChange={(e) => void handleAudioSourceChange(e.target.value)}
        >
          <option value="auto">{t.sidebar.audioAuto}</option>
          <option value="all">{t.sidebar.audioAll}</option>
          <option value="off">{t.sidebar.audioOff}</option>
          {selectedPid !== null && !hasSelectedApp && (
            <option value={audioSourceValue}>{t.sidebar.audioAppPid(selectedPid)}</option>
          )}
          {audioApps.length > 0 && (
            <optgroup label={t.sidebar.audioAppsGroup}>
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
        ? t.sidebar.hwTiers(broadcastStats.activeHwTiers)
        : broadcastStats.isHardwareEncoder
          ? ' (HW)'
          : '';
    const encoderBadge = enc
      ? ` · ${enc}${hasMixedHwSw ? ' (HW+SW)' : hwTierSuffix}`
      : '';

    return (
      <>
        <div className="native-stats-box" title={t.sidebar.nativeStatsTooltip}>
          {activeSourceTitle && (
            <div className="native-source-line" title={activeSourceTitle}>
              {t.sidebar.sourceLabel} <strong>{activeSourceTitle}</strong>
            </div>
          )}
          <div className="native-stats-metrics">
            {width > 0 && height > 0 ? `${width}×${height}` : t.sidebar.capturing}
            {isStandby
              ? ` · ${t.common.standby}`
              : allViewersHidden
                ? t.sidebar.pausedHidden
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
            {t.sidebar.gpuLimitWarning(swViewers.length, activeEncoders.length)}
          </p>
        ) : cpuLimitedSw.length > 0 ? (
          <p className="mesh-warning">
            {t.sidebar.cpuLimitWarning(cpuLimitedSw[0]?.encoderImplementation || 'SW')}
          </p>
        ) : null}
      </>
    );
  };

  return (
    <>
      <aside className="room-sidebar" aria-label={t.sidebar.ariaLabel}>
        {/* Header: Room ID + Copy Invite Link (SRS Section 6) */}
        <header className="sidebar-header">
          <div className="sidebar-room-meta">
            <div className="room-title-row">
              <span
                className={`conn-dot conn-${connectionState}`}
                title={t.sidebar.signalingTooltip(t.common.connectionState[connectionState])}
              />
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
                title={t.sidebar.leaveTitle}
              >
                {t.sidebar.leave}
              </button>
            </div>
          </div>

          <button
            type="button"
            className="btn btn-secondary btn-full btn-sm"
            onClick={() => void handleCopyInvite()}
          >
            {copied ? t.sidebar.inviteCopied : t.sidebar.copyInvite}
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
                {t.sidebar.shareScreen}
              </button>

              {useNativeMode ? (
                <>
                  <label className="preset-picker">
                    <span>{t.sidebar.qualityPreset}</span>
                    <select
                      value={nativePresetId}
                      onChange={(e) => setNativePresetId(e.target.value as NativeQualityPresetId)}
                    >
                      {Object.values(NATIVE_QUALITY_PRESETS).map((preset) => (
                        <option key={preset.id} value={preset.id}>
                          {t.presets[preset.id]}
                        </option>
                      ))}
                    </select>
                  </label>

                  <label className="preset-picker">
                    <span>{t.sidebar.maxBitrate}</span>
                    <select
                      value={nativeBitrateKbps}
                      onChange={(e) => setNativeBitrateKbps(Number(e.target.value))}
                    >
                      {NATIVE_BITRATE_OPTIONS.map((opt) => (
                        <option key={opt.kbps} value={opt.kbps}>
                          {t.bitrates[opt.kbps]}
                        </option>
                      ))}
                    </select>
                  </label>
                </>
              ) : (
                <label className="preset-picker">
                  <span>{t.sidebar.captureTarget}</span>
                  <select
                    value={legacyPresetId}
                    onChange={(e) => setLegacyPresetId(e.target.value as CapturePreset['id'])}
                  >
                    {Object.values(CAPTURE_PRESETS).map((preset) => (
                      <option key={preset.id} value={preset.id}>
                        {t.presets[preset.id]}
                      </option>
                    ))}
                  </select>
                </label>
              )}

              {renderDesktopAudioPicker()}

              {nativeBroadcasterAvailable && (
                <label
                  className="legacy-toggle"
                  title={t.sidebar.legacyToggleTooltip}
                >
                  <input
                    type="checkbox"
                    checked={useLegacyCapture}
                    onChange={(e) => toggleLegacyCapture(e.target.checked)}
                  />
                  <span>{t.sidebar.legacyToggleLabel}</span>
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
                  title={t.sidebar.changeScreenTitle}
                >
                  {t.sidebar.changeScreen}
                </button>
                <button
                  type="button"
                  className="btn btn-danger btn-full"
                  onClick={onStopSharing}
                >
                  {t.sidebar.stopSharing}
                </button>
              </div>
              <div className="sharing-meta">
                <span className="live-dot" aria-hidden="true" />
                <span>
                  {isNativeBroadcasting ? t.sidebar.nativeLive : t.sidebar.broadcasting} ·{' '}
                  {activeViewerCount} {t.common.viewer(activeViewerCount)}
                </span>
                {hasLocalAudio && (
                  <span className="audio-pill" title={localAudioLabel ?? t.sidebar.audioActiveTooltip}>
                    {localAudioLabel ? t.sidebar.audioPillLabel(localAudioLabel) : t.common.audioOn}
                  </span>
                )}
              </div>

              {renderNativeBroadcastStats()}

              {isNativeBroadcasting ? (
                <>
                  <label className="preset-picker">
                    <span>{t.sidebar.qualityPreset}</span>
                    <select
                      value={nativePresetId}
                      onChange={(e) =>
                        void handleNativePresetChange(e.target.value as NativeQualityPresetId)
                      }
                    >
                      {Object.values(NATIVE_QUALITY_PRESETS).map((preset) => (
                        <option key={preset.id} value={preset.id}>
                          {t.presets[preset.id]}
                        </option>
                      ))}
                    </select>
                  </label>

                  <label className="preset-picker">
                    <span>{t.sidebar.maxBitrate}</span>
                    <select
                      value={nativeBitrateKbps}
                      onChange={(e) => void handleNativeBitrateChange(Number(e.target.value))}
                    >
                      {NATIVE_BITRATE_OPTIONS.map((opt) => (
                        <option key={opt.kbps} value={opt.kbps}>
                          {t.bitrates[opt.kbps]}
                        </option>
                      ))}
                    </select>
                  </label>
                </>
              ) : (
                <label className="preset-picker">
                  <span>{t.sidebar.captureTarget}</span>
                  <select
                    value={legacyPresetId}
                    onChange={(e) => setLegacyPresetId(e.target.value as CapturePreset['id'])}
                  >
                    {Object.values(CAPTURE_PRESETS).map((preset) => (
                      <option key={preset.id} value={preset.id}>
                        {t.presets[preset.id]}
                      </option>
                    ))}
                  </select>
                </label>
              )}

              {renderDesktopAudioPicker()}

              {!hasLocalAudio && (
                <div className="mesh-warning">
                  <p style={{ margin: '0 0 0.5rem' }}>
                    {getNoAudioHint(captureSurface, isDesktop, t.sidebar.noAudioHint)}
                  </p>
                  {!isDesktop && (
                    <button
                      type="button"
                      className="btn btn-secondary btn-xs"
                      onClick={() =>
                        void onChangeSource(legacyPresetId, parseAudioChoice(audioSourceValue))
                      }
                    >
                      {t.sidebar.changeSource}
                    </button>
                  )}
                </div>
              )}
              {activeViewerCount > ROOM_LIMITS.recommendedMaxViewersPerBroadcaster && (
                <p className="mesh-warning">
                  {t.sidebar.meshWarning(ROOM_LIMITS.recommendedMaxViewersPerBroadcaster)}
                </p>
              )}
            </div>
          )}
        </section>

        {/* Participant List (SRS Section 6 & FR-1.2) */}
        <section className="sidebar-roster">
          <div className="roster-header">
            <span>{t.sidebar.participants}</span>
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
                        {isSelf && <span className="self-tag">{t.sidebar.youTag}</span>}
                      </span>
                      <span className="roster-status">
                        {participant.isOwner && (
                          <span className="owner-badge" title={t.sidebar.roomOwnerTitle}>
                            {t.common.owner}
                          </span>
                        )}
                        {participant.isSharing ? (
                          <span className="live-badge">{t.common.live}</span>
                        ) : (
                          <span className="idle-label">{t.common.idle}</span>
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
                        {isWatchingThis ? t.sidebar.watching : t.sidebar.watch}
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
                <span>{t.sidebar.banned}</span>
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
                      title={t.sidebar.unbanTitle(banned.name)}
                    >
                      {t.sidebar.unban}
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
