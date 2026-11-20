import { useCallback, useEffect, useState } from 'react';
import {
  CAPTURE_PRESETS,
  ROOM_LIMITS,
  type CapturePreset,
  type RoomParticipant,
} from '@ssp/shared';
import {
  isNativeAudioAvailable,
  listAudioApps,
  type AudioAppInfo,
  type DesktopAudioChoice,
} from '../services/nativeAudio';
import { resolvePublicWebOrigin, type ConnectionState } from '../services/signalingClient';
import type { CaptureSurface } from '../services/webrtcManager';

interface RoomSidebarProps {
  roomId: string;
  selfId: string;
  connectionState: ConnectionState;
  participants: RoomParticipant[];
  isSharing: boolean;
  hasLocalAudio: boolean;
  localAudioLabel: string | null;
  captureSurface: CaptureSurface | null;
  activeViewerCount: number;
  watchingBroadcasterId: string | null;
  onStartSharing: (presetId: CapturePreset['id'], audioChoice?: DesktopAudioChoice) => Promise<void>;
  onChangeSource: (presetId: CapturePreset['id'], audioChoice?: DesktopAudioChoice) => Promise<void>;
  onSwitchDesktopAudioSource: (audioChoice: DesktopAudioChoice) => Promise<boolean>;
  onStopSharing: () => void;
  onWatchBroadcaster: (broadcasterId: string) => void;
  onStopWatching: () => void;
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

export function RoomSidebar({
  roomId,
  selfId,
  connectionState,
  participants,
  isSharing,
  hasLocalAudio,
  localAudioLabel,
  captureSurface,
  activeViewerCount,
  watchingBroadcasterId,
  onStartSharing,
  onChangeSource,
  onSwitchDesktopAudioSource,
  onStopSharing,
  onWatchBroadcaster,
  onStopWatching,
  onLeaveRoom,
}: RoomSidebarProps) {
  const [presetId, setPresetId] = useState<CapturePreset['id']>('1080p30');
  const [audioSourceValue, setAudioSourceValue] = useState<string>('auto');
  const [audioApps, setAudioApps] = useState<AudioAppInfo[]>([]);
  const [isRefreshingApps, setIsRefreshingApps] = useState(false);
  const [copied, setCopied] = useState(false);
  const isDesktop = isNativeAudioAvailable();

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
          <option value="all">All system audio (except SSP)</option>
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

  return (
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
          <button
            type="button"
            className="btn btn-ghost btn-xs"
            onClick={onLeaveRoom}
            title="Leave room"
          >
            Leave
          </button>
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
              onClick={() => void onStartSharing(presetId, parseAudioChoice(audioSourceValue))}
            >
              Share Screen
            </button>

            <label className="preset-picker">
              <span>Capture Target</span>
              <select
                value={presetId}
                onChange={(e) => setPresetId(e.target.value as CapturePreset['id'])}
              >
                {Object.values(CAPTURE_PRESETS).map((preset) => (
                  <option key={preset.id} value={preset.id}>
                    {preset.label}
                  </option>
                ))}
              </select>
            </label>

            {renderDesktopAudioPicker()}
          </>
        ) : (
          <div className="sharing-active-box">
            <div className="sharing-action-row">
              <button
                type="button"
                className="btn btn-secondary btn-full"
                onClick={() => void onChangeSource(presetId, parseAudioChoice(audioSourceValue))}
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
                Broadcasting · {activeViewerCount}{' '}
                {activeViewerCount === 1 ? 'viewer' : 'viewers'}
              </span>
              {hasLocalAudio && (
                <span className="audio-pill" title={localAudioLabel ?? 'Audio active'}>
                  {localAudioLabel ? `Audio: ${localAudioLabel}` : 'Audio ON'}
                </span>
              )}
            </div>

            <label className="preset-picker">
              <span>Capture Target</span>
              <select
                value={presetId}
                onChange={(e) => setPresetId(e.target.value as CapturePreset['id'])}
              >
                {Object.values(CAPTURE_PRESETS).map((preset) => (
                  <option key={preset.id} value={preset.id}>
                    {preset.label}
                  </option>
                ))}
              </select>
            </label>

            {renderDesktopAudioPicker()}

            {!hasLocalAudio && (
              <div className="mesh-warning">
                <p style={{ margin: '0 0 0.5rem' }}>{getNoAudioHint(captureSurface, isDesktop)}</p>
                {!isDesktop && (
                  <button
                    type="button"
                    className="btn btn-secondary btn-xs"
                    onClick={() => void onChangeSource(presetId, parseAudioChoice(audioSourceValue))}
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
                      {participant.isSharing ? (
                        <span className="live-badge">LIVE</span>
                      ) : (
                        <span className="idle-label">Idle</span>
                      )}
                    </span>
                  </div>
                </div>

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
              </li>
            );
          })}
        </ul>
      </section>
    </aside>
  );
}
