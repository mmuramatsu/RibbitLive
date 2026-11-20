import { useCallback, useEffect, useMemo, useState } from 'react';
import type { AudioAppInfo, DesktopAudioChoice } from '../services/nativeAudio';
import {
  listCaptureSources,
  NATIVE_BITRATE_OPTIONS,
  NATIVE_QUALITY_PRESETS,
  type CaptureSource,
  type NativeCodecChoice,
  type NativeQualityPresetId,
} from '../services/nativeBroadcaster';

export interface SourcePickerSelection {
  source: CaptureSource;
  presetId: NativeQualityPresetId;
  bitrateKbps: number;
  codec: NativeCodecChoice;
  audioChoice: DesktopAudioChoice;
  audioSourceValue: string;
}

interface SourcePickerProps {
  isOpen: boolean;
  mode: 'start' | 'change';
  currentSourceId: string | null;
  initialPresetId: NativeQualityPresetId;
  initialBitrateKbps: number;
  initialCodec: NativeCodecChoice;
  initialAudioSourceValue: string;
  audioApps: AudioAppInfo[];
  onRefreshAudioApps: () => Promise<void>;
  onSelect: (selection: SourcePickerSelection) => Promise<void>;
  onCancel: () => void;
  onUseLegacyPicker?: () => void;
}

export function SourcePicker({
  isOpen,
  mode,
  currentSourceId,
  initialPresetId,
  initialBitrateKbps,
  initialCodec,
  initialAudioSourceValue,
  audioApps,
  onRefreshAudioApps,
  onSelect,
  onCancel,
  onUseLegacyPicker,
}: SourcePickerProps) {
  const [sources, setSources] = useState<CaptureSource[]>([]);
  const [loading, setLoading] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<'window' | 'monitor'>('window');
  const [selectedId, setSelectedId] = useState<string | null>(null);

  const [presetId, setPresetId] = useState<NativeQualityPresetId>(initialPresetId);
  const [bitrateKbps, setBitrateKbps] = useState<number>(initialBitrateKbps);
  const [codec, setCodec] = useState<NativeCodecChoice>(initialCodec);
  const [audioValue, setAudioValue] = useState<string>(initialAudioSourceValue);

  const loadSources = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [list] = await Promise.all([listCaptureSources(), onRefreshAudioApps()]);
      setSources(list);
      setSelectedId((prev) => {
        if (prev && list.some((s) => s.id === prev)) return prev;
        if (currentSourceId && list.some((s) => s.id === currentSourceId)) {
          return currentSourceId;
        }
        const firstWindow = list.find((s) => s.kind === 'window');
        return firstWindow?.id ?? list[0]?.id ?? null;
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to list screens and windows.');
    } finally {
      setLoading(false);
    }
  }, [currentSourceId, onRefreshAudioApps]);

  useEffect(() => {
    if (!isOpen) return;
    setActiveTab('window');
    setPresetId(initialPresetId);
    setBitrateKbps(initialBitrateKbps);
    setCodec(initialCodec);
    setAudioValue(initialAudioSourceValue);
    setSubmitting(false);
    void loadSources();
  }, [
    isOpen,
    initialPresetId,
    initialBitrateKbps,
    initialCodec,
    initialAudioSourceValue,
    loadSources,
  ]);

  useEffect(() => {
    if (!isOpen) return;
    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === 'Escape' && !submitting) {
        onCancel();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [isOpen, submitting, onCancel]);

  const monitors = useMemo(
    () => sources.filter((s) => s.kind === 'monitor'),
    [sources],
  );
  const windows = useMemo(
    () => sources.filter((s) => s.kind === 'window'),
    [sources],
  );

  const visibleSources = activeTab === 'monitor' ? monitors : windows;
  const selectedSource = useMemo(
    () => sources.find((s) => s.id === selectedId) ?? null,
    [sources, selectedId],
  );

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

  const handleConfirm = async (overrideSource?: CaptureSource) => {
    const target = overrideSource ?? selectedSource;
    if (!target || submitting) return;
    setSubmitting(true);
    setError(null);
    try {
      await onSelect({
        source: target,
        presetId,
        bitrateKbps,
        codec,
        audioChoice: parseAudioChoice(audioValue),
        audioSourceValue: audioValue,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to start screen capture.');
    } finally {
      setSubmitting(false);
    }
  };

  if (!isOpen) {
    return null;
  }

  const autoAudioPreview =
    audioValue === 'auto' && selectedSource
      ? selectedSource.kind === 'window'
        ? `Auto audio: isolates ${selectedSource.appName} only (excludes Discord & other apps)`
        : 'Auto audio: captures all system audio except SSP'
      : null;

  return (
    <div
      className="picker-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="source-picker-title"
      onClick={(ev) => {
        if (ev.target === ev.currentTarget && !submitting) {
          onCancel();
        }
      }}
    >
      <div className="picker-modal">
        <header className="picker-header">
          <div>
            <h2 id="source-picker-title">
              {mode === 'change' ? 'Switch Screen or Window' : 'Share Your Screen'}
            </h2>
            <p className="picker-subtitle">
              Native borderless capture — no browser popup, direct WASAPI per-app audio.
            </p>
          </div>
          <div className="picker-header-actions">
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => void loadSources()}
              disabled={loading || submitting}
            >
              {loading ? 'Refreshing...' : 'Refresh'}
            </button>
            <button
              type="button"
              className="btn btn-ghost btn-sm"
              onClick={onCancel}
              disabled={submitting}
              aria-label="Close picker"
            >
              ✕
            </button>
          </div>
        </header>

        <div className="picker-tabs" role="tablist">
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === 'window'}
            className={`picker-tab ${activeTab === 'window' ? 'active' : ''}`}
            onClick={() => {
              setActiveTab('window');
              if (selectedSource?.kind !== 'window' && windows[0]) {
                setSelectedId(windows[0].id);
              }
            }}
          >
            Applications <span className="picker-tab-count">{windows.length}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === 'monitor'}
            className={`picker-tab ${activeTab === 'monitor' ? 'active' : ''}`}
            onClick={() => {
              setActiveTab('monitor');
              if (selectedSource?.kind !== 'monitor' && monitors[0]) {
                setSelectedId(monitors[0].id);
              }
            }}
          >
            Screens <span className="picker-tab-count">{monitors.length}</span>
          </button>
        </div>

        {error && <p className="inline-error picker-error">{error}</p>}

        <div className="picker-grid-wrap">
          {loading && sources.length === 0 ? (
            <div className="picker-empty">
              <div className="spinner" aria-hidden="true" />
              <p>Scanning monitors and open windows...</p>
            </div>
          ) : visibleSources.length === 0 ? (
            <div className="picker-empty">
              <p>
                {activeTab === 'window'
                  ? 'No capturable application windows detected. Open an app and click Refresh.'
                  : 'No monitors detected.'}
              </p>
            </div>
          ) : (
            <div className="picker-grid">
              {visibleSources.map((src) => {
                const isSelected = src.id === selectedId;
                const isCurrent = mode === 'change' && src.id === currentSourceId;
                return (
                  <button
                    key={src.id}
                    type="button"
                    className={`source-card ${isSelected ? 'selected' : ''}`}
                    onClick={() => setSelectedId(src.id)}
                    onDoubleClick={() => void handleConfirm(src)}
                  >
                    <div className="source-thumb">
                      {src.thumbnail ? (
                        <img src={src.thumbnail} alt="" draggable={false} />
                      ) : (
                        <div className="source-thumb-placeholder">
                          <span>{src.width === 0 ? 'Minimized Window' : src.appName}</span>
                        </div>
                      )}
                      {src.width > 0 && src.height > 0 && (
                        <span className="source-res-badge">
                          {src.width}×{src.height}
                        </span>
                      )}
                      {isCurrent && <span className="source-live-badge">ACTIVE</span>}
                    </div>
                    <div className="source-meta">
                      <span className="source-title" title={src.title}>
                        {src.title}
                      </span>
                      <span className="source-sub">
                        {src.kind === 'window'
                          ? src.appName
                          : src.isPrimary
                            ? 'Primary display'
                            : 'Display'}
                      </span>
                    </div>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        <section className="picker-settings">
          <label className="picker-setting-field">
            <span>Resolution &amp; FPS</span>
            <select
              value={presetId}
              onChange={(e) => setPresetId(e.target.value as NativeQualityPresetId)}
              disabled={submitting}
            >
              {Object.values(NATIVE_QUALITY_PRESETS).map((p) => (
                <option key={p.id} value={p.id}>
                  {p.label}
                </option>
              ))}
            </select>
          </label>

          <label className="picker-setting-field">
            <span>Max Bitrate</span>
            <select
              value={bitrateKbps}
              onChange={(e) => setBitrateKbps(Number(e.target.value))}
              disabled={submitting}
            >
              {NATIVE_BITRATE_OPTIONS.map((opt) => (
                <option key={opt.kbps} value={opt.kbps}>
                  {opt.label}
                </option>
              ))}
            </select>
          </label>

          {mode === 'start' && (
            <label className="picker-setting-field">
              <span>Codec</span>
              <select
                value={codec}
                onChange={(e) => setCodec(e.target.value as NativeCodecChoice)}
                disabled={submitting}
              >
                <option value="auto">Auto (VP9 30fps / VP8 60fps)</option>
                <option value="vp8">VP8 (Fastest / 60fps)</option>
                <option value="vp9">VP9 (Sharpest text)</option>
                <option value="h264">H.264</option>
              </select>
            </label>
          )}

          <label className="picker-setting-field">
            <span>Audio Source</span>
            <select
              value={audioValue}
              onChange={(e) => setAudioValue(e.target.value)}
              disabled={submitting}
            >
              <option value="auto">Auto (shared window only, else all)</option>
              <option value="all">All system audio (except SSP)</option>
              <option value="off">Off (video only)</option>
              {audioApps.length > 0 && (
                <optgroup label="Specific App Only">
                  {audioApps.map((app) => (
                    <option key={app.pid} value={`pid:${app.pid}`}>
                      {app.isPlaying ? '🔊 ' : app.hasAudioSession ? '• ' : ''}
                      {app.name}
                      {app.title && app.title.toLowerCase() !== app.name.toLowerCase()
                        ? ` — ${app.title.slice(0, 32)}`
                        : ''}
                    </option>
                  ))}
                </optgroup>
              )}
            </select>
          </label>
        </section>

        {autoAudioPreview && <p className="picker-audio-hint">{autoAudioPreview}</p>}

        <footer className="picker-footer">
          <div>
            {onUseLegacyPicker && mode === 'start' && (
              <button
                type="button"
                className="btn btn-ghost btn-xs"
                onClick={onUseLegacyPicker}
                disabled={submitting}
              >
                Use browser capture (legacy)
              </button>
            )}
          </div>
          <div className="picker-footer-actions">
            <button
              type="button"
              className="btn btn-secondary"
              onClick={onCancel}
              disabled={submitting}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-primary"
              disabled={!selectedSource || submitting}
              onClick={() => void handleConfirm()}
            >
              {submitting
                ? mode === 'change'
                  ? 'Switching...'
                  : 'Starting...'
                : mode === 'change'
                  ? 'Switch Screen'
                  : 'Go Live'}
            </button>
          </div>
        </footer>
      </div>
    </div>
  );
}
