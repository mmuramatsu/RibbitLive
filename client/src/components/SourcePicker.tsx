import { useCallback, useEffect, useMemo, useState } from 'react';
import { useI18n } from '../i18n/LanguageContext';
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
  const { t } = useI18n();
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
      setError(err instanceof Error ? err.message : t.sourcePicker.listFailed);
    } finally {
      setLoading(false);
    }
  }, [currentSourceId, onRefreshAudioApps, t.sourcePicker.listFailed]);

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
      setError(err instanceof Error ? err.message : t.sourcePicker.startFailed);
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
        ? t.sourcePicker.autoAudioWindow(selectedSource.appName)
        : t.sourcePicker.autoAudioSystem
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
              {mode === 'change' ? t.sourcePicker.titleChange : t.sourcePicker.titleStart}
            </h2>
          </div>
          <div className="picker-header-actions">
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => void loadSources()}
              disabled={loading || submitting}
            >
              {loading ? t.common.refreshing : t.common.refresh}
            </button>
            <button
              type="button"
              className="btn btn-ghost btn-sm"
              onClick={onCancel}
              disabled={submitting}
              aria-label={t.sourcePicker.closePicker}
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
            {t.sourcePicker.tabApplications}{' '}
            <span className="picker-tab-count">{windows.length}</span>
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
            {t.sourcePicker.tabScreens}{' '}
            <span className="picker-tab-count">{monitors.length}</span>
          </button>
        </div>

        {error && <p className="inline-error picker-error">{error}</p>}

        <div className="picker-grid-wrap">
          {loading && sources.length === 0 ? (
            <div className="picker-empty">
              <div className="spinner" aria-hidden="true" />
              <p>{t.sourcePicker.scanning}</p>
            </div>
          ) : visibleSources.length === 0 ? (
            <div className="picker-empty">
              <p>
                {activeTab === 'window'
                  ? t.sourcePicker.emptyWindows
                  : t.sourcePicker.emptyMonitors}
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
                          <span>
                            {src.width === 0 ? t.sourcePicker.minimizedWindow : src.appName}
                          </span>
                        </div>
                      )}
                      {src.width > 0 && src.height > 0 && (
                        <span className="source-res-badge">
                          {src.width}×{src.height}
                        </span>
                      )}
                      {isCurrent && <span className="source-live-badge">{t.common.active}</span>}
                    </div>
                    <div className="source-meta">
                      <span className="source-title" title={src.title}>
                        {src.title}
                      </span>
                      <span className="source-sub">
                        {src.kind === 'window'
                          ? src.appName
                          : src.isPrimary
                            ? t.sourcePicker.primaryDisplay
                            : t.sourcePicker.display}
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
            <span>{t.sourcePicker.resolutionAndFps}</span>
            <select
              value={presetId}
              onChange={(e) => setPresetId(e.target.value as NativeQualityPresetId)}
              disabled={submitting}
            >
              {Object.values(NATIVE_QUALITY_PRESETS).map((p) => (
                <option key={p.id} value={p.id}>
                  {t.presets[p.id]}
                </option>
              ))}
            </select>
          </label>

          <label className="picker-setting-field">
            <span>{t.sourcePicker.maxBitrate}</span>
            <select
              value={bitrateKbps}
              onChange={(e) => setBitrateKbps(Number(e.target.value))}
              disabled={submitting}
            >
              {NATIVE_BITRATE_OPTIONS.map((opt) => (
                <option key={opt.kbps} value={opt.kbps}>
                  {t.bitrates[opt.kbps]}
                </option>
              ))}
            </select>
          </label>

          {mode === 'start' && (
            <label className="picker-setting-field">
              <span>{t.sourcePicker.codec}</span>
              <select
                value={codec}
                onChange={(e) => setCodec(e.target.value as NativeCodecChoice)}
                disabled={submitting}
              >
                <option value="auto">{t.sourcePicker.codecAuto}</option>
                <option value="vp8">{t.sourcePicker.codecVp8}</option>
                <option value="vp9">{t.sourcePicker.codecVp9}</option>
                <option value="h264">{t.sourcePicker.codecH264}</option>
              </select>
            </label>
          )}

          <label className="picker-setting-field">
            <span>{t.sourcePicker.audioSource}</span>
            <select
              value={audioValue}
              onChange={(e) => setAudioValue(e.target.value)}
              disabled={submitting}
            >
              <option value="auto">{t.sidebar.audioAuto}</option>
              <option value="all">{t.sidebar.audioAll}</option>
              <option value="off">{t.sidebar.audioOff}</option>
              {audioApps.length > 0 && (
                <optgroup label={t.sourcePicker.audioAppsGroup}>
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
                {t.sidebar.legacyToggleLabel}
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
              {t.common.cancel}
            </button>
            <button
              type="button"
              className="btn btn-primary"
              disabled={!selectedSource || submitting}
              onClick={() => void handleConfirm()}
            >
              {submitting
                ? mode === 'change'
                  ? t.sourcePicker.switching
                  : t.sourcePicker.starting
                : mode === 'change'
                  ? t.sourcePicker.switchScreen
                  : t.sourcePicker.goLive}
            </button>
          </div>
        </footer>
      </div>
    </div>
  );
}
