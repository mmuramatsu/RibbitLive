import { useEffect, useState } from 'react';
import { isTauri } from '@tauri-apps/api/core';
import { useI18n } from '../i18n/LanguageContext';
import {
  DESKTOP_WINDOWS_DOWNLOAD_PATH,
  fetchDesktopReleaseMetadata,
  type DesktopReleaseMetadata,
} from '../services/desktopRelease';

interface DesktopDownloadButtonProps {
  variant: 'lobby' | 'sidebar';
}

function DownloadIcon({ size }: { size: number }) {
  return (
    <svg
      className="desktop-download-icon"
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.1"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M12 3v12" />
      <path d="m7 10 5 5 5-5" />
      <path d="M5 20h14" />
    </svg>
  );
}

export function DesktopDownloadButton({ variant }: DesktopDownloadButtonProps) {
  const { t } = useI18n();
  const isDesktopApp = isTauri();
  const [release, setRelease] = useState<DesktopReleaseMetadata | null>(null);

  useEffect(() => {
    if (isDesktopApp) return;
    let active = true;
    void fetchDesktopReleaseMetadata().then((meta) => {
      if (active && meta) {
        setRelease(meta);
      }
    });
    return () => {
      active = false;
    };
  }, [isDesktopApp]);

  if (isDesktopApp) {
    return null;
  }

  const href = release?.downloadUrl ?? DESKTOP_WINDOWS_DOWNLOAD_PATH;
  const versionLabel = release?.version ? `v${release.version}` : null;
  const title = versionLabel
    ? t.download.titleWithVersion(versionLabel)
    : t.download.titleDefault;

  // When a direct .exe redirect is available, avoid target="_blank" so the download starts
  // cleanly without flashing a blank tab (GitHub responds with Content-Disposition: attachment).
  // Fall back to a new tab if redirecting to the GitHub Releases page (or while loading in a room)
  // so an active session is never navigated away.
  const openInNewTab =
    release?.available === false || (variant === 'sidebar' && release === null);

  if (variant === 'sidebar') {
    return (
      <a
        href={href}
        target={openInNewTab ? '_blank' : undefined}
        rel={openInNewTab ? 'noopener noreferrer' : undefined}
        className="btn btn-ghost btn-xs desktop-download-compact"
        title={title}
        aria-label={title}
      >
        <DownloadIcon size={14} />
        <span>{t.common.app}</span>
      </a>
    );
  }

  return (
    <a
      href={href}
      target={openInNewTab ? '_blank' : undefined}
      rel={openInNewTab ? 'noopener noreferrer' : undefined}
      className="desktop-download-btn"
      title={title}
      aria-label={title}
    >
      <DownloadIcon size={16} />
      <span className="desktop-download-label">{t.download.label}</span>
      <span className="desktop-download-tag">{versionLabel ?? t.download.windows}</span>
    </a>
  );
}
