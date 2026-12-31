import { useState } from 'react';
import type { Update } from '@tauri-apps/plugin-updater';
import { useI18n } from '../i18n/LanguageContext';
import {
  dismissPendingUpdate,
  installAppUpdate,
  type UpdateProgress,
} from '../services/updater';

interface UpdatePromptProps {
  update: Update;
  onDismiss: () => void;
  onInstallingChange?: (installing: boolean) => void;
}

export function UpdatePrompt({
  update,
  onDismiss,
  onInstallingChange,
}: UpdatePromptProps) {
  const { t } = useI18n();
  const [progress, setProgress] = useState<UpdateProgress | null>(null);
  const [error, setError] = useState<string | null>(null);

  const isBusy = progress !== null;

  const handleInstall = async () => {
    setError(null);
    setProgress({
      phase: 'downloading',
      downloadedBytes: 0,
      totalBytes: null,
      percent: 0,
    });
    onInstallingChange?.(true);

    try {
      await installAppUpdate(update, (next) => {
        setProgress(next);
      });
    } catch (err) {
      const detail = err instanceof Error ? err.message : String(err);
      setError(t.update.failed(detail));
      setProgress(null);
      onInstallingChange?.(false);
    }
  };

  const handleLater = () => {
    if (isBusy) return;
    dismissPendingUpdate();
    onDismiss();
  };

  const notes = update.body?.trim();
  const shortNotes =
    notes && notes.length > 180 ? `${notes.slice(0, 179).trimEnd()}…` : notes;

  return (
    <div className="update-banner" role="region" aria-label={t.update.regionLabel}>
      <div className="update-banner-header">
        <div>
          <span className="update-title">{t.update.available(update.version)}</span>
          <span className="update-current">{t.update.current(update.currentVersion)}</span>
        </div>
      </div>

      {shortNotes && <p className="update-notes">{shortNotes}</p>}

      {error && (
        <p className="inline-error" role="alert">
          {error}
        </p>
      )}

      {progress ? (
        <div className="update-progress-wrap">
          <div className="update-progress-label">
            <span>
              {progress.phase === 'installing'
                ? t.update.installing
                : t.update.downloading}
            </span>
            {progress.percent !== null && <span>{progress.percent}%</span>}
          </div>
          <div className="update-progress-track" aria-hidden="true">
            <div
              className="update-progress-fill"
              style={{ width: `${progress.percent ?? 25}%` }}
            />
          </div>
        </div>
      ) : (
        <div className="update-actions">
          <button
            type="button"
            className="btn btn-primary btn-sm"
            onClick={() => void handleInstall()}
          >
            {t.update.updateAndRestart}
          </button>
          <button
            type="button"
            className="btn btn-ghost btn-sm"
            onClick={handleLater}
          >
            {t.update.later}
          </button>
        </div>
      )}
    </div>
  );
}
