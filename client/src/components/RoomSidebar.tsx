import { useState } from 'react';
import {
  CAPTURE_PRESETS,
  ROOM_LIMITS,
  type CapturePreset,
  type RoomParticipant,
} from '@ssp/shared';
import type { ConnectionState } from '../services/signalingClient';
import { isNativeAudioAvailable } from '../services/nativeAudio';
import type { CaptureSurface } from '../services/webrtcManager';

interface RoomSidebarProps {
  roomId: string;
  selfId: string;
  connectionState: ConnectionState;
  participants: RoomParticipant[];
  isSharing: boolean;
  hasLocalAudio: boolean;
  captureSurface: CaptureSurface | null;
  activeViewerCount: number;
  watchingBroadcasterId: string | null;
  onStartSharing: (presetId: CapturePreset['id'], includeSystemAudio?: boolean) => Promise<void>;
  onStopSharing: () => void;
  onWatchBroadcaster: (broadcasterId: string) => void;
  onStopWatching: () => void;
  onLeaveRoom: () => void;
}

function getNoAudioHint(surface: CaptureSurface | null, isDesktop: boolean): string {
  if (isDesktop) {
    return 'System audio sharing is off (or unavailable). Enable "Share system audio" and click Change Source to capture desktop/app sound.';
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

export function RoomSidebar({
  roomId,
  selfId,
  connectionState,
  participants,
  isSharing,
  hasLocalAudio,
  captureSurface,
  activeViewerCount,
  watchingBroadcasterId,
  onStartSharing,
  onStopSharing,
  onWatchBroadcaster,
  onStopWatching,
  onLeaveRoom,
}: RoomSidebarProps) {
  const [presetId, setPresetId] = useState<CapturePreset['id']>('1080p30');
  const [includeSystemAudio, setIncludeSystemAudio] = useState(true);
  const [copied, setCopied] = useState(false);
  const isDesktop = isNativeAudioAvailable();

  const handleCopyInvite = async () => {
    const inviteUrl = `${window.location.origin}/room/${encodeURIComponent(roomId)}`;
    try {
      await navigator.clipboard.writeText(inviteUrl);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    } catch {
      window.prompt('Copy room invite link:', inviteUrl);
    }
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
              onClick={() => void onStartSharing(presetId, includeSystemAudio)}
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

            {isDesktop && (
              <label className="audio-toggle">
                <input
                  type="checkbox"
                  checked={includeSystemAudio}
                  onChange={(e) => setIncludeSystemAudio(e.target.checked)}
                />
                <span>Share system audio (native, no echo)</span>
              </label>
            )}
          </>
        ) : (
          <div className="sharing-active-box">
            <button
              type="button"
              className="btn btn-danger btn-full"
              onClick={onStopSharing}
            >
              Stop Sharing
            </button>
            <div className="sharing-meta">
              <span className="live-dot" aria-hidden="true" />
              <span>
                Broadcasting · {activeViewerCount}{' '}
                {activeViewerCount === 1 ? 'viewer' : 'viewers'}
              </span>
              {hasLocalAudio && <span className="audio-pill">Audio ON</span>}
            </div>
            {!hasLocalAudio && (
              <div className="mesh-warning">
                <p style={{ margin: '0 0 0.5rem' }}>{getNoAudioHint(captureSurface, isDesktop)}</p>
                {isDesktop && (
                  <label className="audio-toggle" style={{ marginBottom: '0.5rem' }}>
                    <input
                      type="checkbox"
                      checked={includeSystemAudio}
                      onChange={(e) => setIncludeSystemAudio(e.target.checked)}
                    />
                    <span>Share system audio</span>
                  </label>
                )}
                <button
                  type="button"
                  className="btn btn-secondary btn-xs"
                  onClick={() => void onStartSharing(presetId, includeSystemAudio)}
                >
                  Change Source
                </button>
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
