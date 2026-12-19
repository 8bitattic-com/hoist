// Audio output: each frame's samples are scheduled to play straight after
// the previous frame's. Plain buffer sources, not an AudioWorklet, because a
// page opened from disk cannot load a worklet module.

// How far ahead to start after running dry, and the most audio to queue.
const AUDIO_LEAD = 0.05;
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

  // Plays interleaved samples; mono plays on both sides.
  play(pcm) {
    const { context, channels } = this;
    const now = context.currentTime;
    if (this.next < now) this.next = now + AUDIO_LEAD;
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
