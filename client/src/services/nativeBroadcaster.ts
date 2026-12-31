import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { DesktopAudioChoice } from './nativeAudio';

export type CaptureSourceKind = 'monitor' | 'window';

export interface CaptureSource {
  id: string;
  kind: CaptureSourceKind;
  title: string;
  appName: string;
  pid: number | null;
  width: number;
  height: number;
  isPrimary: boolean;
  thumbnail: string | null;
}

export interface NativeIceServer {
  urls: string[];
  username?: string;
  password?: string;
}

export type NativeCodecChoice = 'auto' | 'vp8' | 'vp9' | 'h264';

export type NativeQualityPresetId = '1080p30' | '1080p60' | 'native30' | 'native60';

export interface NativeQualityPreset {
  id: NativeQualityPresetId;
  label: string;
  maxWidth: number;
  maxHeight: number;
  maxFps: number;
  contentHint: 'detail' | 'motion';
}

export const NATIVE_QUALITY_PRESETS: Record<NativeQualityPresetId, NativeQualityPreset> = {
  '1080p30': {
    id: '1080p30',
    label: '1080p · 30 fps (Sharp / Default)',
    maxWidth: 1920,
    maxHeight: 1080,
    maxFps: 30,
    contentHint: 'detail',
  },
  '1080p60': {
    id: '1080p60',
    label: '1080p · 60 fps (High Motion)',
    maxWidth: 1920,
    maxHeight: 1080,
    maxFps: 60,
    contentHint: 'motion',
  },
  native30: {
    id: 'native30',
    label: 'Native Resolution · 30 fps',
    maxWidth: 0,
    maxHeight: 0,
    maxFps: 30,
    contentHint: 'detail',
  },
  native60: {
    id: 'native60',
    label: 'Native Resolution · 60 fps',
    maxWidth: 0,
    maxHeight: 0,
    maxFps: 60,
    contentHint: 'motion',
  },
};

export const NATIVE_BITRATE_OPTIONS = [
  { kbps: 3000, label: '3 Mbps (Low bandwidth)' },
  { kbps: 6000, label: '6 Mbps (Balanced / Default)' },
  { kbps: 10000, label: '10 Mbps (High quality)' },
  { kbps: 15000, label: '15 Mbps (Ultra / LAN)' },
] as const;

export interface NativeStartOptions {
  sourceId: string;
  maxWidth: number;
  maxHeight: number;
  maxFps: number;
  contentHint: 'detail' | 'motion';
  bitrateKbps: number;
  codec?: NativeCodecChoice;
  audioChoice: DesktopAudioChoice;
  iceServers: NativeIceServer[];
}

export interface NativeChangeSourceOptions {
  sourceId: string;
  maxWidth?: number;
  maxHeight?: number;
  maxFps?: number;
  contentHint?: 'detail' | 'motion';
  bitrateKbps?: number;
  audioChoice?: DesktopAudioChoice;
}

export interface NativeQualityOptions {
  maxWidth?: number;
  maxHeight?: number;
  maxFps?: number;
  contentHint?: 'detail' | 'motion';
  bitrateKbps?: number;
}

export interface NativeStartResult {
  sourceId: string;
  sourceKind: CaptureSourceKind;
  sourceTitle: string;
  width: number;
  height: number;
  hasAudio: boolean;
  audioLabel: string | null;
  audioWarning: string | null;
}

export interface NativeAudioStatus {
  hasAudio: boolean;
  audioLabel: string | null;
  audioWarning: string | null;
}

export interface NativeIceCandidateDto {
  candidate: string;
  sdpMid?: string | null;
  sdpMLineIndex?: number | null;
}

export interface NativeViewerStats {
  viewerId: string;
  state: string;
  width: number;
  height: number;
  fps: number;
  bitrateKbps: number;
  targetBitrateKbps: number;
  encoderImplementation: string;
  isHardwareEncoder: boolean;
  rttMs: number | null;
  qualityLimitation: string;
  tier?: string;
}

export interface NativeBroadcastStats {
  isActive: boolean;
  sourceTitle: string;
  captureWidth: number;
  captureHeight: number;
  captureFps: number;
  readbackMs: number;
  yuvMs: number;
  gpuEncodeMs: number;
  viewerCount: number;
  activeVideoViewers: number;
  encoderImplementation: string;
  isHardwareEncoder: boolean;
  hwSingleEncode: boolean;
  activeHwTiers: number;
  totalBitrateKbps: number;
  viewers: NativeViewerStats[];
}

export type NativeSignalEvent =
  | { kind: 'offer'; viewerId: string; sdp: string }
  | { kind: 'iceCandidate'; viewerId: string; candidate: NativeIceCandidateDto }
  | { kind: 'viewerState'; viewerId: string; state: string; viewerCount: number }
  | { kind: 'captureEnded'; reason: string }
  | { kind: 'audioChanged'; hasAudio: boolean; audioLabel: string | null }
  | { kind: 'error'; message: string };

const NATIVE_SIGNAL_EVENT = 'native://signal';

let cachedAvailability: boolean | null = null;

export async function isNativeBroadcasterSupported(): Promise<boolean> {
  if (!isTauri()) {
    return false;
  }
  if (cachedAvailability !== null) {
    return cachedAvailability;
  }
  try {
    cachedAvailability = await invoke<boolean>('native_is_available');
    return cachedAvailability;
  } catch {
    cachedAvailability = false;
    return false;
  }
}

export async function listCaptureSources(): Promise<CaptureSource[]> {
  if (!isTauri()) {
    return [];
  }
  return invoke<CaptureSource[]>('list_capture_sources');
}

export async function startNativeBroadcast(
  options: NativeStartOptions,
): Promise<NativeStartResult> {
  return invoke<NativeStartResult>('native_start_broadcast', { options });
}

export async function changeNativeSource(
  options: NativeChangeSourceOptions,
): Promise<NativeStartResult> {
  return invoke<NativeStartResult>('native_change_source', { options });
}

export async function updateNativeQuality(options: NativeQualityOptions): Promise<void> {
  await invoke('native_update_quality', { options });
}

export async function setNativeAudioSource(
  choice: DesktopAudioChoice,
): Promise<NativeAudioStatus> {
  return invoke<NativeAudioStatus>('native_set_audio_source', { choice });
}

export async function addNativeViewer(viewerId: string): Promise<number> {
  return invoke<number>('native_add_viewer', { viewerId });
}

export async function handleNativeAnswer(viewerId: string, sdp: string): Promise<void> {
  await invoke('native_handle_answer', { viewerId, sdp });
}

export async function handleNativeIce(
  viewerId: string,
  candidate: NativeIceCandidateDto,
): Promise<void> {
  await invoke('native_handle_ice', { viewerId, candidate });
}

export async function removeNativeViewer(viewerId: string): Promise<number> {
  return invoke<number>('native_remove_viewer', { viewerId });
}

export async function updateNativeViewerConstraints(
  viewerId: string,
  visible: boolean,
  maxWidth?: number,
  maxHeight?: number,
): Promise<void> {
  await invoke('native_update_viewer_constraints', {
    viewerId,
    visible,
    maxWidth: maxWidth ?? null,
    maxHeight: maxHeight ?? null,
  });
}

export async function stopNativeBroadcast(): Promise<void> {
  await invoke('native_stop_broadcast');
}

export async function getNativeBroadcastStats(): Promise<NativeBroadcastStats> {
  return invoke<NativeBroadcastStats>('native_get_stats');
}

export async function onNativeSignal(
  handler: (event: NativeSignalEvent) => void,
): Promise<UnlistenFn> {
  return listen<NativeSignalEvent>(NATIVE_SIGNAL_EVENT, (ev) => {
    handler(ev.payload);
  });
}
