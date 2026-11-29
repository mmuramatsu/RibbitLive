import { useEffect, useRef, useState } from 'react';
import type { RoomParticipant } from '@ribbitlive/shared';
import type { StreamStats } from '../services/webrtcManager';

interface MainStageProps {
  broadcaster: RoomParticipant | null;
  remoteStream: MediaStream | null;
  hasRemoteAudio: boolean;
  streamStats: StreamStats | null;
  isSelfSharing: boolean;
  hasLocalAudio: boolean;
  activeViewerCount: number;
  onStopWatching: () => void;
}

function formatBitrate(kbps: number): string {
  if (kbps >= 1000) {
    return `${(kbps / 1000).toFixed(1)} Mbps`;
  }
  return `${kbps} kbps`;
}

export function MainStage({
  broadcaster,
  remoteStream,
  hasRemoteAudio,
  streamStats,
  isSelfSharing,
  hasLocalAudio,
  activeViewerCount,
  onStopWatching,
}: MainStageProps) {
  const stageContainerRef = useRef<HTMLDivElement | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);

  const [volume, setVolume] = useState(1);
  const [isMuted, setIsMuted] = useState(false);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [autoplayMutedNotice, setAutoplayMutedNotice] = useState(false);

  const volumeRef = useRef(volume);
  const isMutedRef = useRef(isMuted);
  volumeRef.current = volume;
  isMutedRef.current = isMuted;

  const isViewing = Boolean(broadcaster);

  // Attach incoming MediaStream to <video> element without interrupting playback (SRS Section 6)
  useEffect(() => {
    const video = videoRef.current;
    if (!video) return;

    if (!remoteStream) {
      if (video.srcObject !== null) {
        video.srcObject = null;
      }
      setAutoplayMutedNotice(false);
      return;
    }

    let cancelled = false;

    const ensurePlaying = () => {
      if (cancelled) return;
      video.volume = volumeRef.current;
      video.muted = isMutedRef.current;

      const playPromise = video.play();
      if (playPromise) {
        playPromise.catch((err: unknown) => {
          if (cancelled) return;
          // Only mute on explicit autoplay policy blocks — NEVER on AbortError
          // (which fires during React StrictMode double-effects or rapid track arrival).
          if (err instanceof DOMException && err.name === 'NotAllowedError') {
            video.muted = true;
            setIsMuted(true);
            setAutoplayMutedNotice(true);
            void video.play().catch(() => {});
          }
        });
      }
    };

    if (video.srcObject !== remoteStream) {
      video.srcObject = remoteStream;
      setAutoplayMutedNotice(false);
    }

    ensurePlaying();

    // When a second track (e.g., audio arriving right after video) is added to the
    // assembled MediaStream, re-verify playback and audio volume state.
    const handleAddTrack = () => {
      ensurePlaying();
    };
    remoteStream.addEventListener('addtrack', handleAddTrack);

    return () => {
      cancelled = true;
      remoteStream.removeEventListener('addtrack', handleAddTrack);
    };
  }, [remoteStream, isViewing]);

  useEffect(() => {
    const video = videoRef.current;
    if (!video) return;
    video.volume = volume;
    video.muted = isMuted;
  }, [volume, isMuted]);

  useEffect(() => {
    const handleFullscreenChange = () => {
      setIsFullscreen(Boolean(document.fullscreenElement));
    };
    document.addEventListener('fullscreenchange', handleFullscreenChange);
    return () => document.removeEventListener('fullscreenchange', handleFullscreenChange);
  }, []);

  const toggleMute = () => {
    setAutoplayMutedNotice(false);
    setIsMuted((prev) => {
      const next = !prev;
      const video = videoRef.current;
      if (video) {
        video.muted = next;
        if (!next && video.paused) {
          void video.play().catch(() => {});
        }
      }
      return next;
    });
  };

  const toggleFullscreen = async () => {
    const container = stageContainerRef.current;
    if (!container) return;
    try {
      if (document.fullscreenElement) {
        await document.exitFullscreen();
      } else {
        await container.requestFullscreen();
      }
    } catch {
      // Ignore fullscreen denial
    }
  };

  const effectiveHasAudio = hasRemoteAudio || Boolean(streamStats?.hasAudioTrack);

  return (
    <section className="main-stage" ref={stageContainerRef} aria-label="Main Stage">
      {!isViewing ? (
        <div className="stage-empty">
          <div className="empty-icon" aria-hidden="true">
            <svg width="48" height="48" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5">
              <rect x="2" y="3" width="20" height="14" rx="2" />
              <path d="M8 21h8M12 17v4" />
            </svg>
          </div>
          <h2>No Stream Selected</h2>
          <p>
            Select a sharing user from the sidebar to watch, or click <strong>Share Screen</strong>{' '}
            to broadcast.
          </p>
          {isSelfSharing && (
            <div className="broadcasting-pill">
              <span className="live-dot" aria-hidden="true" />
              You are broadcasting ({hasLocalAudio ? 'video + audio' : 'video only'}) ·{' '}
              {activeViewerCount} {activeViewerCount === 1 ? 'viewer' : 'viewers'} connected
            </div>
          )}
        </div>
      ) : (
        <div className="stage-player">
          <div className="stage-top-bar">
            <div className="watching-label">
              <span className="live-badge">LIVE</span>
              <span>Watching {broadcaster?.name}</span>
            </div>

            {autoplayMutedNotice && (
              <button type="button" className="btn btn-warning btn-sm" onClick={toggleMute}>
                Audio muted by browser — Click to unmute
              </button>
            )}
          </div>

          <video
            ref={videoRef}
            className="stage-video"
            autoPlay
            playsInline
          />

          {!remoteStream && (
            <div className="stage-connecting-overlay">
              <div className="spinner" aria-hidden="true" />
              <p>Establishing P2P connection to {broadcaster?.name}...</p>
            </div>
          )}

          {/* Bottom Control Bar Overlay (SRS Section 6 & FR-3.4) */}
          <div className="stage-controls">
            <div className="controls-left">
              {effectiveHasAudio ? (
                <>
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    onClick={toggleMute}
                    aria-label={isMuted ? 'Unmute audio' : 'Mute audio'}
                  >
                    {isMuted || volume === 0 ? 'Muted' : 'Audio'}
                  </button>

                  <input
                    type="range"
                    className="volume-slider"
                    min={0}
                    max={1}
                    step={0.05}
                    value={isMuted ? 0 : volume}
                    onChange={(e) => {
                      const nextVol = Number(e.target.value);
                      setVolume(nextVol);
                      if (nextVol > 0 && isMuted) {
                        setIsMuted(false);
                        setAutoplayMutedNotice(false);
                      }
                    }}
                    aria-label="Volume"
                  />
                </>
              ) : (
                <span
                  className="no-audio-badge"
                  title="No audio track is being transmitted by the broadcaster"
                >
                  No Audio
                </span>
              )}
            </div>

            <div className="controls-center">
              <div className="stats-badge" title="WebRTC live stream statistics">
                <span
                  className={`conn-dot conn-${streamStats?.connectionState ?? 'connecting'}`}
                  aria-hidden="true"
                />
                {streamStats && streamStats.width > 0 ? (
                  <span>
                    {streamStats.width}×{streamStats.height} · {streamStats.fps} fps
                    {streamStats.bitrateKbps > 0 ? ` · ${formatBitrate(streamStats.bitrateKbps)}` : ''}
                    {effectiveHasAudio
                      ? streamStats.audioBitrateKbps > 0
                        ? ` · Audio ${streamStats.audioBitrateKbps} kbps`
                        : ' · Audio ON'
                      : ' · No audio'}
                    {streamStats.rttMs !== null ? ` · ${streamStats.rttMs} ms` : ''}
                  </span>
                ) : (
                  <span>Connecting...</span>
                )}
              </div>
            </div>

            <div className="controls-right">
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={() => void toggleFullscreen()}
              >
                {isFullscreen ? 'Exit Fullscreen' : 'Fullscreen'}
              </button>
              <button type="button" className="btn btn-danger btn-sm" onClick={onStopWatching}>
                Stop Watching
              </button>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
