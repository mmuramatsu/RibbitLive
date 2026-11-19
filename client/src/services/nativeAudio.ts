import { Channel, invoke, isTauri } from '@tauri-apps/api/core';

export type NativeAudioMode = 'process-loopback' | 'endpoint-loopback';

export interface NativeAudioFormat {
  sampleRate: number;
  channels: number;
  mode: NativeAudioMode;
}

export interface NativeAudioCapture {
  track: MediaStreamTrack;
  mode: NativeAudioMode;
  stop: () => void;
}

const TARGET_SAMPLE_RATE = 48000;

export function isNativeAudioAvailable(): boolean {
  return isTauri();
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
 * Starts native Windows WASAPI system audio capture via Tauri IPC and bridges
 * incoming stereo 48 kHz f32 PCM chunks into a standard WebRTC-compatible
 * MediaStreamTrack through an AudioWorklet -> MediaStreamAudioDestinationNode.
 */
export async function startNativeSystemAudio(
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
    const channel = new Channel<ArrayBuffer | ArrayBufferView>();
    channel.onmessage = (buf) => {
      if (stopped || !node) return;
      if (buf instanceof ArrayBuffer) {
        node.port.postMessage(buf, [buf]);
      } else if (ArrayBuffer.isView(buf)) {
        const copy = new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength).slice().buffer;
        node.port.postMessage(copy, [copy]);
      }
    };

    const format = await invoke<NativeAudioFormat>('start_system_audio', {
      onChunk: channel,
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

    const stop = () => {
      if (stopped) return;
      stopped = true;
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
    };

    return {
      track,
      mode: format.mode,
      stop,
    };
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
