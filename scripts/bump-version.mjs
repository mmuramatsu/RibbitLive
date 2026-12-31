#!/usr/bin/env node
import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

const rawVersion = process.argv[2]?.trim().replace(/^v/, '');
if (!rawVersion || !/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(rawVersion)) {
  console.error('Usage: npm run version:bump -- <major.minor.patch>');
  process.exit(1);
}

const root = process.cwd();

const jsonFiles = [
  'package.json',
  'packages/shared/package.json',
  'server/package.json',
  'client/package.json',
  'client/src-tauri/tauri.conf.json',
];

for (const rel of jsonFiles) {
  const abs = resolve(root, rel);
  const content = JSON.parse(readFileSync(abs, 'utf8'));
  content.version = rawVersion;
  writeFileSync(abs, `${JSON.stringify(content, null, 2)}\n`, 'utf8');
}

const cargoPath = resolve(root, 'client/src-tauri/Cargo.toml');
const cargoRaw = readFileSync(cargoPath, 'utf8');
const cargoUpdated = cargoRaw.replace(
  /^(version\s*=\s*")[^"]+(")/m,
  `$1${rawVersion}$2`,
);
writeFileSync(cargoPath, cargoUpdated, 'utf8');

const cargoLockPath = resolve(root, 'client/src-tauri/Cargo.lock');
const cargoLockRaw = readFileSync(cargoLockPath, 'utf8');
const cargoLockUpdated = cargoLockRaw.replace(
  /(\[\[package\]\]\r?\nname = "ribbit-live"\r?\nversion = ")[^"]+(")/,
  `$1${rawVersion}$2`,
);
writeFileSync(cargoLockPath, cargoLockUpdated, 'utf8');

console.log(`Updated workspace and Tauri version to ${rawVersion}`);
