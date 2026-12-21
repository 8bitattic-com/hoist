// Audio output: each frame's samples are scheduled to play straight after
// the previous frame's. Plain buffer sources, not an AudioWorklet, because a
// page opened from disk cannot load a worklet module. At normal speed the
// host runs frames to keep AUDIO_TARGET queued, so the game keeps pace with
// the sound card's clock and the queue never drifts dry.

// How far ahead to start after running dry, how much to keep queued, and
// the most to queue.
const AUDIO_LEAD = 0.05;
const AUDIO_TARGET = 0.08;
const AUDIO_MAX_QUEUED = 0.15;

class AudioOut {
  constructor(sampleRate, channels) {
    this.context = new AudioContext({ sampleRate });
    this.channels = channels;
    this.next = 0;
    // Browsers start audio suspended until the page is interacted with.
    this.resume = () => this.context.resume();
    window.addEventListener("keydown", this.resume, { once: true });
    window.addEventListener("pointerdown", this.resume, { once: true });
  }

  // Whether sound is playing (browsers hold it until the page is used).
  get running() { return this.context.state === "running"; }

  // Seconds of sound queued and not yet played.
  get queued() { return Math.max(0, this.next - this.context.currentTime); }

  // Plays interleaved samples; mono plays on both sides.
  play(pcm) {
    const { context, channels } = this;
    const now = context.currentTime;
    // Start on a whole sample, so each frame's samples follow the last's
    // exactly rather than between two of the output's.
    if (this.next < now) this.next = Math.ceil((now + AUDIO_LEAD) * context.sampleRate) / context.sampleRate;
    else if (this.next > now + AUDIO_MAX_QUEUED) return;
    const frames = pcm.length / channels;
    const buffer = context.createBuffer(channels, frames, context.sampleRate);
    for (let c = 0; c < channels; c++) {
      const out = buffer.getChannelData(c);
      for (let i = 0; i < frames; i++) out[i] = pcm[i * channels + c];
    }
    const source = context.createBufferSource();
    source.buffer = buffer;
    source.connect(context.destination);
    source.start(this.next);
    this.next += buffer.duration;
  }

  close() {
    window.removeEventListener("keydown", this.resume);
    window.removeEventListener("pointerdown", this.resume);
    this.context.close();
  }
}
