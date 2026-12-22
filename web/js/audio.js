// Audio output through a ring buffer in shared memory. The game's worker
// writes each frame's samples straight into it, and an AudioWorklet plays
// them on the browser's audio thread, so sound never waits on the page.
// At normal speed the worker runs frames to keep AUDIO_TARGET queued, so
// the game keeps pace with the sound card's clock; a frame that takes
// longer than the queue lasts makes it keep more for a while.

// How much to queue before playing after running dry; how much to keep
// queued, at least and (after the sound has run dry, which raises it a
// step at a time) at most; and the most to queue at all (more is dropped).
const AUDIO_LEAD = 0.03;
const AUDIO_TARGET = 0.04;
const AUDIO_MOST = 0.12;
const AUDIO_MAX_QUEUED = 0.2;

// Frames the ring holds: a power of two, so its counters wrap cleanly.
const AUDIO_RING_FRAMES = 1 << 15;

// Interleaved samples in shared memory, written by one thread and read by
// another. Its header counts frames written, frames read (both wrapping
// 32-bit), times the reader ran dry, and the most frames to queue.
// Self-contained: the worker and the worklet run it from its source text.
class AudioRing {
  static create(frames, channels, limit) {
    const ring = new AudioRing({
      header: new SharedArrayBuffer(16),
      data: new SharedArrayBuffer(frames * channels * 4),
      channels,
    });
    Atomics.store(ring.header, 3, limit);
    return ring;
  }

  // From `shared`, what create made and `shared` hands over.
  constructor(shared) {
    this.shared = shared;
    this.header = new Int32Array(shared.header);
    this.data = new Float32Array(shared.data);
    this.channels = shared.channels;
    this.mask = this.data.length / this.channels - 1;
  }

  // Frames written and not yet read.
  queued() { return (Atomics.load(this.header, 0) - Atomics.load(this.header, 1)) | 0; }

  // How often the reader has run dry.
  dry() { return Atomics.load(this.header, 2); }

  // Writes interleaved samples, as many whole frames as fit under the
  // limit.
  write(samples) {
    const { header, data, channels, mask } = this;
    const n = Math.min(samples.length / channels, Atomics.load(header, 3) - this.queued());
    const w = Atomics.load(header, 0);
    for (let i = 0; i < n; i++) {
      const at = ((w + i) & mask) * channels;
      for (let c = 0; c < channels; c++) data[at + c] = samples[i * channels + c];
    }
    Atomics.store(header, 0, (w + Math.max(n, 0)) | 0);
  }

  // Reads up to the length of `out`'s channels into them, a mono ring
  // playing on every channel; returns the frames read.
  read(out) {
    const { header, data, channels, mask } = this;
    const n = Math.min(out[0].length, this.queued());
    const r = Atomics.load(header, 1);
    for (let c = 0; c < out.length; c++) {
      const from = Math.min(c, channels - 1), o = out[c];
      for (let i = 0; i < n; i++) o[i] = data[((r + i) & mask) * channels + from];
      o.fill(0, n);
    }
    Atomics.store(header, 1, (r + n) | 0);
    return n;
  }
}

// The worklet: plays the ring. After running dry it waits for `lead`
// frames before playing again, so a late frame costs one gap, not many.
// Self-contained, with AudioRing: it runs from their source text.
function hoistAudioWorklet() {
  class HoistAudio extends AudioWorkletProcessor {
    constructor({ processorOptions }) {
      super();
      this.ring = new AudioRing(processorOptions.ring);
      this.lead = processorOptions.lead;
      this.dry = true;
    }

    process(_inputs, [out]) {
      if (this.dry && this.ring.queued() < this.lead) {
        for (const o of out) o.fill(0);
        return true;
      }
      const wasDry = this.dry;
      this.dry = this.ring.read(out) < out[0].length;
      if (this.dry && !wasDry) Atomics.add(this.ring.header, 2, 1);
      return true;
    }
  }
  registerProcessor("hoist-audio", HoistAudio);
}

class AudioOut {
  static async create(sampleRate, channels) {
    const context = new AudioContext({ sampleRate });
    const ring = AudioRing.create(AUDIO_RING_FRAMES, channels, Math.ceil(AUDIO_MAX_QUEUED * sampleRate));
    const source = `"use strict";\n${AudioRing}\n(${hoistAudioWorklet})();\n`;
    const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
    try {
      await context.audioWorklet.addModule(url);
    } finally {
      URL.revokeObjectURL(url);
    }
    const node = new AudioWorkletNode(context, "hoist-audio", {
      numberOfInputs: 0,
      outputChannelCount: [2],
      processorOptions: { ring: ring.shared, lead: Math.ceil(AUDIO_LEAD * sampleRate) },
    });
    node.connect(context.destination);
    return new AudioOut(context, ring);
  }

  constructor(context, ring) {
    this.context = context;
    this.ring = ring;
    // Browsers start audio suspended until the page is interacted with.
    this.resume = () => this.context.resume();
    window.addEventListener("keydown", this.resume, { once: true });
    window.addEventListener("pointerdown", this.resume, { once: true });
  }

  // Whether sound is playing (browsers hold it until the page is used).
  get running() { return this.context.state === "running"; }

  // Seconds of sound queued and not yet played.
  get queued() { return this.ring.queued() / this.context.sampleRate; }

  close() {
    window.removeEventListener("keydown", this.resume);
    window.removeEventListener("pointerdown", this.resume);
    this.context.close();
  }
}
