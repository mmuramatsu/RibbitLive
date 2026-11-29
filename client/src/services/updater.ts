import { getVersion } from '@tauri-apps/api/app';
import { isTauri } from '@tauri-apps/api/core';
import { relaunch } from '@tauri-apps/plugin-process';
import { check, type DownloadEvent, type Update } from '@tauri-apps/plugin-updater';
import { isPackagedDesktopApp } from './signalingClient';

export interface UpdateProgress {
  phase: 'downloading' | 'installing';
  downloadedBytes: number;
  totalBytes: number | null;
  percent: number | null;
}

let autoCheckedThisSession = false;
let cachedPendingUpdate: Update | null = null;

export async function getDesktopAppVersion(): Promise<string | null> {
  if (!isTauri()) {
    return null;
  }
  try {
    return await getVersion();
  } catch {
    return null;
  }
}

/**
 * Checks GitHub Releases (`latest.json`) for a newer signed desktop build.
 * Runs automatically at most once per app launch unless `force = true`.
 * Never throws during automatic background checks so offline/unreleased repos stay quiet.
 */
export async function checkForAppUpdate(force = false): Promise<Update | null> {
  if (!isPackagedDesktopApp()) {
    return null;
  }

  if (!force && autoCheckedThisSession) {
    return cachedPendingUpdate;
  }
  autoCheckedThisSession = true;

  try {
    const update = await check({ timeout: 10_000 });
    cachedPendingUpdate = update;
    return update;
  } catch (err) {
    if (force) {
      throw err;
    }
    console.info('[Ribbit Live] Update check skipped or unavailable:', err);
    return null;
  }
}

export function dismissPendingUpdate(): void {
  cachedPendingUpdate = null;
}

export async function installAppUpdate(
  update: Update,
  onProgress?: (progress: UpdateProgress) => void,
): Promise<void> {
  let downloadedBytes = 0;
  let totalBytes: number | null = null;

  await update.downloadAndInstall((event: DownloadEvent) => {
    switch (event.event) {
      case 'Started': {
        totalBytes = event.data.contentLength ?? null;
        downloadedBytes = 0;
        onProgress?.({
          phase: 'downloading',
          downloadedBytes: 0,
          totalBytes,
          percent: totalBytes ? 0 : null,
        });
        break;
      }
      case 'Progress': {
        downloadedBytes += event.data.chunkLength;
        const percent =
          totalBytes && totalBytes > 0
            ? Math.min(100, Math.round((downloadedBytes / totalBytes) * 100))
            : null;
        onProgress?.({
          phase: 'downloading',
          downloadedBytes,
          totalBytes,
          percent,
        });
        break;
      }
      case 'Finished': {
        onProgress?.({
          phase: 'installing',
          downloadedBytes,
          totalBytes,
          percent: 100,
        });
        break;
      }
    }
  });

  cachedPendingUpdate = null;
  await relaunch();
}
