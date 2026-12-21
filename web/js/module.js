// A loaded game module: a thin wrapper over its hoist_* exports. The host
// knows nothing about any console; everything comes from these exports and
// the module's hoist_info() description.

const ABI_VERSION = 1;

class GameModule {
  static async load(bytes) {
    const { instance } = await WebAssembly.instantiate(bytes, {});
    return new GameModule(instance.exports);
  }

  constructor(exports) {
    this.w = exports;
    const abi = exports.hoist_abi_version?.();
    if (abi !== ABI_VERSION) throw new Error(`module ABI ${abi}, host expects ${ABI_VERSION}`);
    // Call first, then view memory: a call can grow memory and detach old views.
    const ptr = exports.hoist_info(), len = exports.hoist_info_len();
    if (len === 0) throw new Error(this.error());
    this.info = JSON.parse(this.text(ptr, len));
  }

  bytes(ptr, len) { return new Uint8Array(this.w.memory.buffer, ptr, len); }
  text(ptr, len) { return new TextDecoder().decode(this.bytes(ptr, len)); }
  error() { return this.text(this.w.hoist_error(), this.w.hoist_error_len()); }

  init() {
    this.w.hoist_set_time(Date.now() / 1000);
    if (this.w.hoist_init() !== 0) throw new Error(this.error());
  }

  reset() { this.w.hoist_reset(); }

  // Runs one frame with each port's button mask and axis values, after
  // plugging controllers in or out as `plugs` says ([port, 1 or 0] pairs)
  // and changing discs if `media` says to (a disc's number from 0, or -1 to
  // open the lid): true once it is done, false when the game waits for disc
  // sectors (supply them, then resume()). Throws if the game stops.
  runFrame({ buttons, axes, media, plugs }) {
    for (const [port, on] of plugs ?? []) this.w.hoist_input_connect?.(port, on);
    if (media !== undefined) this.w.hoist_media_insert?.(media);
    buttons.forEach((mask, port) => this.w.hoist_input_buttons(port, mask));
    axes.forEach((values, port) => values.forEach((v, i) => this.w.hoist_input_axis(port, i, v)));
    return this.resume();
  }

  // Carries on with a frame that waited for disc sectors.
  resume() {
    const r = this.w.hoist_run_frame();
    if (r < 0) throw new Error(this.error());
    return r === 0;
  }

  // The disc sectors the game waits for.
  mediaWanted() {
    return { first: this.w.hoist_media_first(), count: this.w.hoist_media_count() };
  }

  // The disc in the drive, or that it is closing on, from 0; -1 with the
  // lid open.
  mediaDisc() {
    return this.w.hoist_media_disc ? this.w.hoist_media_disc() : 0;
  }

  // Hands over whole sectors from `first`, of the disc in the drive.
  supplyMedia(first, bytes) {
    const p = this.w.hoist_media_buffer(bytes.length);
    this.bytes(p, bytes.length).set(bytes);
    this.w.hoist_media_supply(first);
  }

  video() {
    const w = this.w.hoist_video_width(), h = this.w.hoist_video_height(), p = this.w.hoist_video();
    return new ImageData(new Uint8ClampedArray(this.w.memory.buffer, p, w * h * 4).slice(), w, h);
  }

  // This frame's interleaved samples, or null if there are none.
  audio() {
    const p = this.w.hoist_audio(), n = this.w.hoist_audio_frames() * this.info.audio.channels;
    return n ? new Float32Array(this.w.memory.buffer, p, n).slice() : null;
  }

  // Strength of each port's rumble, 0 to 1.
  rumble() { return this.info.ports.map((_, port) => this.w.hoist_rumble?.(port) ?? 0); }

  // A copy of a save slot, or null if the slot is empty.
  save(slot) {
    const p = this.w.hoist_save(slot), n = this.w.hoist_save_size(slot);
    return n ? this.bytes(p, n).slice() : null;
  }

  loadSave(slot, data) {
    const p = this.w.hoist_save(slot), n = this.w.hoist_save_size(slot);
    this.bytes(p, n).set(data.subarray(0, n));
  }

  saveDirty(slot) { return this.w.hoist_save_dirty(slot) !== 0; }

  // Code that was not compiled and ran through the interpreter instead: the
  // module's misses document (builds learn from it), or null for modules
  // built before the export existed.
  // A number that changes whenever the misses do, or null for modules
  // built before the export existed.
  missesVersion() {
    return this.w.hoist_misses_version ? this.w.hoist_misses_version() : null;
  }

  misses() {
    if (!this.w.hoist_misses) return null;
    const p = this.w.hoist_misses(), n = this.w.hoist_misses_len();
    return n ? JSON.parse(this.text(p, n)) : null;
  }
}
