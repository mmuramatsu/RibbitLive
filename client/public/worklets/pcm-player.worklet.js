/**
 * AudioWorkletProcessor that plays interleaved stereo 32-bit float PCM chunks
 * streamed from Tauri's native WASAPI loopback capture thread.
 *
 * Uses a bounded ring buffer to absorb OS/IPC jitter while preventing
 * unbounded A/V drift (~30-40 ms steady-state latency, 100 ms hard ceiling).
 */
class PcmPlayerProcessor extends AudioWorkletProcessor {
  constructor() {
    super();

    this.channels = 2;
    this.capacityFrames = 48000; // 1.0 s ring buffer @ 48 kHz
    this.capacitySamples = this.capacityFrames * this.channels;
    this.buffer = new Float32Array(this.capacitySamples);

    this.readIdx = 0;
    this.writeIdx = 0;
    this.availableFrames = 0;

    // Wait for ~30 ms before starting after silence/underrun so scheduling jitter
    // doesn't cause micro-stutters; trim down to 40 ms if latency ever exceeds 100 ms.
    this.primeFrames = 1440; // 30 ms
    this.targetFrames = 1920; // 40 ms
    this.maxFrames = 4800; // 100 ms
    this.primed = false;

    this.port.onmessage = (event) => {
      const data = event.data;
      if (data instanceof ArrayBuffer) {
        this.enqueue(new Float32Array(data));
      } else if (data && data.type === 'reset') {
        this.readIdx = 0;
        this.writeIdx = 0;
        this.availableFrames = 0;
        this.primed = false;
      }
    };
  }

  enqueue(samples) {
    const incomingFrames = Math.floor(samples.length / this.channels);
    if (incomingFrames <= 0) return;

    const incomingSamples = incomingFrames * this.channels;

    // If incoming chunk alone exceeds capacity, keep only its tail.
    let srcOffset = 0;
    let framesToWrite = incomingFrames;
    if (framesToWrite >= this.capacityFrames) {
      this.readIdx = 0;
      this.writeIdx = 0;
      this.availableFrames = 0;
      framesToWrite = this.targetFrames;
      srcOffset = incomingSamples - framesToWrite * this.channels;
    }

    // Drop oldest frames if writing would overflow the ring buffer.
    const overflowFrames = this.availableFrames + framesToWrite - this.capacityFrames;
    if (overflowFrames > 0) {
      this.dropOldestFrames(overflowFrames);
    }

    const samplesToWrite = framesToWrite * this.channels;
    const firstPart = Math.min(samplesToWrite, this.capacitySamples - this.writeIdx);
    this.buffer.set(samples.subarray(srcOffset, srcOffset + firstPart), this.writeIdx);

    const remaining = samplesToWrite - firstPart;
    if (remaining > 0) {
      this.buffer.set(
        samples.subarray(srcOffset + firstPart, srcOffset + samplesToWrite),
        0,
      );
      this.writeIdx = remaining;
    } else {
      this.writeIdx = (this.writeIdx + firstPart) % this.capacitySamples;
    }

    this.availableFrames += framesToWrite;

    // Bound steady-state latency so audio never drifts behind video.
    if (this.availableFrames > this.maxFrames) {
      this.dropOldestFrames(this.availableFrames - this.targetFrames);
    }

    if (!this.primed && this.availableFrames >= this.primeFrames) {
      this.primed = true;
    }
  }

  dropOldestFrames(count) {
    const clamped = Math.min(count, this.availableFrames);
    if (clamped <= 0) return;
    this.readIdx = (this.readIdx + clamped * this.channels) % this.capacitySamples;
    this.availableFrames -= clamped;
  }

  process(_inputs, outputs) {
    const output = outputs[0];
    if (!output || output.length === 0) {
      return true;
    }

    const left = output[0];
    const right = output.length > 1 ? output[1] : null;
    const blockFrames = left.length;

    if (!this.primed || this.availableFrames < blockFrames) {
      left.fill(0);
      if (right) right.fill(0);
      if (this.availableFrames === 0) {
        this.primed = false;
      }
      return true;
    }

    let r = this.readIdx;
    const cap = this.capacitySamples;
    const buf = this.buffer;

    for (let i = 0; i < blockFrames; i++) {
      const l = buf[r];
      const rr = buf[r + 1];
      left[i] = l;
      if (right) {
        right[i] = rr;
      }
      r += 2;
      if (r >= cap) {
        r = 0;
      }
    }

    this.readIdx = r;
    this.availableFrames -= blockFrames;
    return true;
  }
}

registerProcessor('pcm-player', PcmPlayerProcessor);
