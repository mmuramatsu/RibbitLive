#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';

const env = { ...process.env };
const extraArgs = process.argv.slice(2);

if (!env.TAURI_SIGNING_PRIVATE_KEY) {
  const defaultKeyPath = join(homedir(), '.tauri', 'ribbitlive.key');
  if (existsSync(defaultKeyPath)) {
    env.TAURI_SIGNING_PRIVATE_KEY = defaultKeyPath;
    env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ??= '';
  } else {
    console.warn(
      '[Ribbit Live] TAURI_SIGNING_PRIVATE_KEY not set and ~/.tauri/ribbitlive.key not found; building unsigned bundle without updater .sig artifacts.',
    );
    extraArgs.push('--config', JSON.stringify({ bundle: { createUpdaterArtifacts: false } }));
  }
}

const isWin = process.platform === 'win32';
const cmd = isWin ? 'npx.cmd' : 'npx';
const result = spawnSync(cmd, ['tauri', 'build', ...extraArgs], {
  stdio: 'inherit',
  env,
  shell: isWin,
});

process.exit(result.status ?? 1);
