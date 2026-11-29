import { Channel, invoke, isTauri } from '@tauri-apps/api/core';

export type NativeAudioMode = 'app-loopback' | 'process-loopback' | 'endpoint-loopback';

export interface NativeAudioFormat {
  sampleRate: number;
  channels: number;
  mode: NativeAudioMode;
  targetPid: number | null;
}

export interface AudioAppInfo {
  pid: number;
  name: string;
  title: string;
  isPlaying: boolean;
  hasAudioSession: boolean;
}

export type DesktopAudioChoice =
  | { kind: 'auto' }
  | { kind: 'all' }
  | { kind: 'off' }
  | { kind: 'app'; pid: number; label: string };

export interface NativeAudioCapture {
  track: MediaStreamTrack;
  mode: NativeAudioMode;
  targetPid: number | null;
  switchTarget: (targetPid: number | null) => Promise<NativeAudioFormat>;
  pauseCapture: () => void;
  stop: () => void;
}

const TARGET_SAMPLE_RATE = 48000;

export function isNativeAudioAvailable(): boolean {
  return isTauri();
}

export async function listAudioApps(): Promise<AudioAppInfo[]> {
  if (!isNativeAudioAvailable()) {
    return [];
  }
  return invoke<AudioAppInfo[]>('list_audio_apps');
}

export async function resolveCaptureTarget(trackLabel: string): Promise<AudioAppInfo | null> {
  if (!isNativeAudioAvailable() || !trackLabel.trim()) {
    return null;
  }
  try {
    return await invoke<AudioAppInfo | null>('resolve_capture_target', { trackLabel });
  } catch {
    return null;
  }
}

/**
 * Creates and resumes an AudioContext inside a user-gesture handler BEFORE
 * awaiting `getDisplayMedia()`, so WebView2's autoplay policy never leaves
 * the context suspended after the picker closes.
 */
export function prepareNativeAudioContext(): AudioContext | null {
  if (!isNativeAudioAvailable()) {
    return null;
  }
  const ctx = new AudioContext({
    sampleRate: TARGET_SAMPLE_RATE,
    latencyHint: 'interactive',
  });
  void ctx.resume().catch(() => {});
  return ctx;
}

/**
 * Starts native Windows WASAPI loopback capture via Tauri IPC and bridges
 * incoming stereo 48 kHz f32 PCM chunks into a standard WebRTC-compatible
 * MediaStreamTrack through an AudioWorklet -> MediaStreamAudioDestinationNode.
 *
 * - `targetPid = number`: captures ONLY that app + its child process tree (excludes Discord/other apps).
 * - `targetPid = null`: captures all system audio except Ribbit Live itself.
 */
export async function startNativeSystemAudio(
  targetPid: number | null = null,
  existingContext?: AudioContext | null,
): Promise<NativeAudioCapture> {
  const ctx =
    existingContext ??
    new AudioContext({
      sampleRate: TARGET_SAMPLE_RATE,
      latencyHint: 'interactive',
    });

  let node: AudioWorkletNode | null = null;
  let dest: MediaStreamAudioDestinationNode | null = null;

  try {
    if (ctx.state === 'suspended') {
      await ctx.resume();
    }

    const workletUrl = new URL('/worklets/pcm-player.worklet.js', window.location.origin).href;
    await ctx.audioWorklet.addModule(workletUrl);

    node = new AudioWorkletNode(ctx, 'pcm-player', {
      numberOfInputs: 0,
      numberOfOutputs: 1,
      outputChannelCount: [2],
    });
    dest = ctx.createMediaStreamDestination();
    node.connect(dest);

    let stopped = false;
    let generation = 0;

    const createChunkChannel = (gen: number): Channel<ArrayBuffer | ArrayBufferView> => {
      const ch = new Channel<ArrayBuffer | ArrayBufferView>();
      ch.onmessage = (buf) => {
        if (stopped || gen !== generation || !node) return;
        if (buf instanceof ArrayBuffer) {
          node.port.postMessage(buf, [buf]);
        } else if (ArrayBuffer.isView(buf)) {
          const copy = new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength).slice().buffer;
          node.port.postMessage(copy, [copy]);
        }
      };
      return ch;
    };

    const initialChannel = createChunkChannel(generation);
    const initialFormat = await invoke<NativeAudioFormat>('start_system_audio', {
      onChunk: initialChannel,
      targetPid,
    });

    const track = dest.stream.getAudioTracks()[0];
    if (!track) {
      void invoke('stop_system_audio').catch(() => {});
      throw new Error('Failed to create audio MediaStreamTrack from AudioWorklet destination.');
    }

    track.enabled = true;
    if ('contentHint' in track) {
      track.contentHint = 'music';
    }

    const capture: NativeAudioCapture = {
      track,
      mode: initialFormat.mode,
      targetPid: initialFormat.targetPid,

      async switchTarget(nextTargetPid: number | null): Promise<NativeAudioFormat> {
        if (stopped) {
          throw new Error('Native audio capture has already been stopped.');
        }
        generation += 1;
        const myGen = generation;
        try {
          node?.port.postMessage({ type: 'reset' });
        } catch {
          // Ignore
        }
        const nextChannel = createChunkChannel(myGen);
        const nextFormat = await invoke<NativeAudioFormat>('start_system_audio', {
          onChunk: nextChannel,
          targetPid: nextTargetPid,
        });
        if (!stopped && myGen === generation) {
          capture.mode = nextFormat.mode;
          capture.targetPid = nextFormat.targetPid;
          track.enabled = true;
        }
        return nextFormat;
      },

      pauseCapture() {
        if (stopped) return;
        generation += 1;
        void invoke('stop_system_audio').catch(() => {});
        try {
          node?.port.postMessage({ type: 'reset' });
        } catch {
          // Ignore
        }
        track.enabled = false;
      },

      stop() {
        if (stopped) return;
        stopped = true;
        generation += 1;
        void invoke('stop_system_audio').catch(() => {});
        try {
          track.stop();
        } catch {
          // Ignore
        }
        try {
          node?.port.postMessage({ type: 'reset' });
          node?.disconnect();
        } catch {
          // Ignore
        }
        void ctx.close().catch(() => {});
      },
    };

    return capture;
  } catch (err) {
    try {
      node?.disconnect();
    } catch {
      // Ignore
    }
    void ctx.close().catch(() => {});
    throw err;
  }
}
