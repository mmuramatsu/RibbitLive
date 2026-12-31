import { useEffect, useRef, useState } from 'react';
import type { RoomParticipant } from '@ribbitlive/shared';
import { useI18n } from '../i18n/LanguageContext';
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
  onViewerConstraintsChange: (visible: boolean, maxWidth?: number, maxHeight?: number) => void;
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
  onViewerConstraintsChange,
}: MainStageProps) {
  const { t } = useI18n();
  const stageContainerRef = useRef<HTMLDivElement | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const onConstraintsRef = useRef(onViewerConstraintsChange);
  onConstraintsRef.current = onViewerConstraintsChange;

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

  // Report viewer tab/window visibility and rendered <video> physical pixel size so the
  // broadcaster can pause video encoding while hidden (#2) and match display resolution (#3).
  useEffect(() => {
    if (!isViewing) return;

    const HIDE_DEBOUNCE_MS = 1500;
    const SHRINK_DEBOUNCE_MS = 500;
    const GROW_DEBOUNCE_MS = 150;
    const SIZE_JITTER_PX = 64;

    let hideTimer: number | null = null;
    let resizeTimer: number | null = null;
    let lastReportedVisible: boolean | null = null;
    let lastReportedWidth = 0;
    let lastReportedHeight = 0;

    const clearHideTimer = () => {
      if (hideTimer !== null) {
        window.clearTimeout(hideTimer);
        hideTimer = null;
      }
    };

    const clearResizeTimer = () => {
      if (resizeTimer !== null) {
        window.clearTimeout(resizeTimer);
        resizeTimer = null;
      }
    };

    const measurePhysicalSize = (): { w: number; h: number } | null => {
      const target = videoRef.current ?? stageContainerRef.current;
      if (!target) return null;
      const rect = target.getBoundingClientRect();
      if (rect.width < 32 || rect.height < 32) return null;
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      return {
        w: Math.max(64, Math.round(rect.width * dpr)),
        h: Math.max(64, Math.round(rect.height * dpr)),
      };
    };

    const emit = (visible: boolean, dims?: { w: number; h: number } | null) => {
      lastReportedVisible = visible;
      if (visible && dims) {
        lastReportedWidth = dims.w;
        lastReportedHeight = dims.h;
        onConstraintsRef.current(true, dims.w, dims.h);
      } else if (visible) {
        onConstraintsRef.current(true);
      } else {
        onConstraintsRef.current(false);
      }
    };

    const scheduleSizeUpdate = (immediate = false) => {
      if (document.hidden) return;
      const dims = measurePhysicalSize();
      if (!dims) return;

      const hasPrior = lastReportedWidth > 0 && lastReportedHeight > 0;
      const dw = Math.abs(dims.w - lastReportedWidth);
      const dh = Math.abs(dims.h - lastReportedHeight);
      if (hasPrior && lastReportedVisible === true && !immediate && dw < SIZE_JITTER_PX && dh < SIZE_JITTER_PX) {
        return;
      }

      clearResizeTimer();
      if (immediate || !hasPrior) {
        emit(true, dims);
        return;
      }

      const isGrowing = dims.w > lastReportedWidth || dims.h > lastReportedHeight;
      const delayMs = isGrowing ? GROW_DEBOUNCE_MS : SHRINK_DEBOUNCE_MS;
      resizeTimer = window.setTimeout(() => {
        resizeTimer = null;
        if (!document.hidden) {
          emit(true, measurePhysicalSize() ?? dims);
        }
      }, delayMs);
    };

    const handleVisibilityChange = () => {
      if (document.hidden) {
        clearResizeTimer();
        clearHideTimer();
        hideTimer = window.setTimeout(() => {
          hideTimer = null;
          if (document.hidden) {
            emit(false);
          }
        }, HIDE_DEBOUNCE_MS);
      } else {
        // Returning to the stream resumes video immediately with zero debounce.
        clearHideTimer();
        clearResizeTimer();
        emit(true, measurePhysicalSize());
      }
    };

    const handleWindowResize = () => {
      scheduleSizeUpdate(false);
    };

    const handleFullscreenForConstraints = () => {
      // Entering fullscreen snaps scale_resolution_down_by back to 1.0 immediately.
      scheduleSizeUpdate(Boolean(document.fullscreenElement));
    };

    // Emit initial state as soon as viewing starts.
    if (document.hidden) {
      emit(false);
    } else {
      emit(true, measurePhysicalSize());
    }

    document.addEventListener('visibilitychange', handleVisibilityChange);
    document.addEventListener('fullscreenchange', handleFullscreenForConstraints);
    window.addEventListener('resize', handleWindowResize);

    let observer: ResizeObserver | null = null;
    const observedEl = videoRef.current ?? stageContainerRef.current;
    if (observedEl && typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(() => {
        scheduleSizeUpdate(false);
      });
      observer.observe(observedEl);
    }

    return () => {
      clearHideTimer();
      clearResizeTimer();
      document.removeEventListener('visibilitychange', handleVisibilityChange);
      document.removeEventListener('fullscreenchange', handleFullscreenForConstraints);
      window.removeEventListener('resize', handleWindowResize);
      observer?.disconnect();
    };
  }, [isViewing, broadcaster?.id]);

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
    <section className="main-stage" ref={stageContainerRef} aria-label={t.mainStage.ariaLabel}>
      {!isViewing ? (
        <div className="stage-empty">
          <div className="empty-icon" aria-hidden="true">
            <svg width="48" height="48" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5">
              <rect x="2" y="3" width="20" height="14" rx="2" />
              <path d="M8 21h8M12 17v4" />
            </svg>
          </div>
          <h2>{t.mainStage.noStreamSelected}</h2>
          <p>
            {t.mainStage.emptyPrefix}
            <strong>{t.mainStage.emptyAction}</strong>
            {t.mainStage.emptySuffix}
          </p>
          {isSelfSharing && (
            <div className="broadcasting-pill">
              <span className="live-dot" aria-hidden="true" />
              {t.mainStage.broadcasting(
                hasLocalAudio ? t.common.videoAndAudio : t.common.videoOnly,
                activeViewerCount,
              )}
            </div>
          )}
        </div>
      ) : (
        <div className="stage-player">
          <div className="stage-top-bar">
            <div className="watching-label">
              <span className="live-badge">{t.common.live}</span>
              <span>{t.mainStage.watching(broadcaster?.name ?? '')}</span>
            </div>

            {autoplayMutedNotice && (
              <button type="button" className="btn btn-warning btn-sm" onClick={toggleMute}>
                {t.mainStage.autoplayMuted}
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
              <p>{t.mainStage.establishingConnection(broadcaster?.name ?? '')}</p>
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
                    aria-label={isMuted ? t.mainStage.unmuteAudio : t.mainStage.muteAudio}
                  >
                    {isMuted || volume === 0 ? t.common.muted : t.common.audio}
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
                    aria-label={t.mainStage.volume}
                  />
                </>
              ) : (
                <span
                  className="no-audio-badge"
                  title={t.mainStage.noAudioTooltip}
                >
                  {t.common.noAudio}
                </span>
              )}
            </div>

            <div className="controls-center">
              <div className="stats-badge" title={t.mainStage.statsTooltip}>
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
                        ? t.mainStage.audioBitrate(streamStats.audioBitrateKbps)
                        : ` · ${t.common.audioOn}`
                      : ` · ${t.common.noAudio}`}
                    {streamStats.rttMs !== null ? ` · ${streamStats.rttMs} ms` : ''}
                  </span>
                ) : (
                  <span>{t.mainStage.connecting}</span>
                )}
              </div>
            </div>

            <div className="controls-right">
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={() => void toggleFullscreen()}
              >
                {isFullscreen ? t.mainStage.exitFullscreen : t.mainStage.fullscreen}
              </button>
              <button type="button" className="btn btn-danger btn-sm" onClick={onStopWatching}>
                {t.mainStage.stopWatching}
              </button>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
