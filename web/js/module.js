// A loaded game module: a thin wrapper over its hoist_* exports. The host
// knows nothing about any console; everything comes from these exports and
// the module's hoist_info() description.

const ABI_VERSION = 3;

// The controllers there are, in order of number: those of the device in each
// of `ports` (hoist_info's), which `devices` numbers, or -1 for none.
function pluggedIn(ports, devices = ports.map(() => 0)) {
  return ports.flatMap((port, n) => port.devices[devices[n]]?.controllers ?? []).sort((a, b) => a.number - b.number);
}

// The memory a module's binary (`bytes`) imports: its initial and largest
// size, in 64 KiB pages.
function moduleMemory(bytes) {
  const b = new Uint8Array(bytes);
  let at = 8;
  const leb = () => {
    let v = 0, shift = 0, byte;
    do {
      byte = b[at++];
      v += (byte & 0x7f) * 2 ** shift;
      shift += 7;
    } while (byte & 0x80);
    return v;
  };
  const skipName = () => { const n = leb(); at += n; };
  while (at < b.length) {
    const id = b[at++], size = leb(), end = at + size;
    if (id !== 2) { at = end; continue; }
    for (let n = leb(); n > 0; n--) {
      skipName();
      skipName();
      const kind = b[at++];
      if (kind === 0) leb();
      else if (kind === 1 || kind === 2) {
        if (kind === 1) at++;
        const flags = b[at++], initial = leb(), maximum = flags & 1 ? leb() : undefined;
        if (kind === 2) return { initial, maximum };
      } else if (kind === 3) at += 2;
    }
    break;
  }
  throw new Error("the module imports no memory: it was built for an older host");
}

// What a module imports besides its memory: the few WASI calls Rust's
// standard library makes. `spawn(arg)` starts a thread running the
// module's wasi_thread_start(tid, arg) and returns its tid, or a negative
// number if it can't. `say(line)` gets the lines it prints.
function moduleImports(memory, spawn, say = (line) => console.error(line)) {
  const view = () => new DataView(memory.buffer);
  const stderr = [];
  const wasi = {
    // Fixed bytes: hash tables seeded alike every run keep runs alike.
    random_get: (ptr, len) => { new Uint8Array(memory.buffer, ptr, len).fill(0); return 0; },
    environ_get: () => 0,
    environ_sizes_get: (count, size) => { view().setUint32(count, 0, true); view().setUint32(size, 0, true); return 0; },
    clock_time_get: (id, _precision, out) => {
      const ns = id === 0 ? BigInt(Date.now()) * 1000000n : BigInt(Math.round(performance.now() * 1e6));
      view().setBigUint64(out, ns, true);
      return 0;
    },
    // Output (panic messages), a line at a time.
    fd_write: (_fd, iovs, count, written) => {
      const v = view();
      let total = 0;
      for (let i = 0; i < count; i++) {
        const ptr = v.getUint32(iovs + i * 8, true), len = v.getUint32(iovs + i * 8 + 4, true);
        stderr.push(...new Uint8Array(memory.buffer, ptr, len));
        total += len;
      }
      for (let nl; (nl = stderr.indexOf(10)) >= 0;) {
        say(new TextDecoder().decode(new Uint8Array(stderr.splice(0, nl + 1))).trimEnd());
      }
      v.setUint32(written, total, true);
      return 0;
    },
    proc_exit: (code) => { throw new Error(`the module exited (${code})`); },
    sched_yield: () => 0,
  };
  return { env: { memory }, wasi_snapshot_preview1: wasi, wasi: { "thread-spawn": (arg) => (spawn ? spawn(arg) : -1) } };
}

// A helper thread's worker: runs one thread of a module on its shared
// memory. Self-contained: it runs from its own source text, with
// moduleImports'.
function hoistHelper() {
  onmessage = ({ data: { module, memory, tid, arg } }) => {
    const instance = new WebAssembly.Instance(module, moduleImports(memory, null));
    instance.exports.wasi_thread_start(tid, arg);
    close();
  };
}

class GameModule {
  // Loads a module's binary on a new shared memory. `spawn(module, memory,
  // tid, arg)` starts a helper thread's worker (with hoistHelper); without
  // it, the module runs on one thread.
  static async load(bytes, spawn = null) {
    if (typeof SharedArrayBuffer === "undefined") {
      throw new Error("this page can't share memory between threads: serve it with `hoist serve`, not from disk");
    }
    const module = await WebAssembly.compile(bytes);
    const memory = new WebAssembly.Memory({ ...moduleMemory(bytes), shared: true });
    let tid = 0;
    const start = spawn && ((arg) => {
      tid += 1;
      spawn(module, memory, tid, arg);
      return tid;
    });
    const printed = [];
    const say = (line) => {
      console.error(line);
      printed.push(line);
    };
    const instance = await WebAssembly.instantiate(module, moduleImports(memory, start, say));
    instance.exports._initialize?.();
    const game = new GameModule(instance.exports, memory);
    // A game on discs: its packed discs' index (packed.js), and what play
    // reads after what (discmap.js), if it was built with any.
    const [index, map] = ["hoist-index", "hoist-discmap"].map((name) => WebAssembly.Module.customSections(module, name)[0]);
    game.packed = index ? { index, map } : null;
    // What it printed: only a crash prints, to say why.
    game.printed = printed;
    return game;
  }

  constructor(exports, memory) {
    this.w = exports;
    this.memory = memory;
    const abi = exports.hoist_abi_version?.();
    if (abi !== ABI_VERSION) throw new Error(`module ABI ${abi}, host expects ${ABI_VERSION}`);
    // Call first, then view memory: a call can grow memory and detach old views.
    const ptr = exports.hoist_info(), len = exports.hoist_info_len();
    if (len === 0) throw new Error(this.error());
    this.info = JSON.parse(this.text(ptr, len));
  }

  bytes(ptr, len) { return new Uint8Array(this.memory.buffer, ptr, len); }
  // A copy first: text can't be decoded straight from shared memory.
  text(ptr, len) { return new TextDecoder().decode(this.bytes(ptr, len).slice()); }
  error() { return this.text(this.w.hoist_error(), this.w.hoist_error_len()); }

  // Run parallel work on up to `n` threads, this one included; returns how
  // many there are. Call before init().
  setThreads(n) { return this.w.hoist_set_threads(n); }

  init() {
    this.w.hoist_set_time(Date.now() / 1000);
    if (this.w.hoist_init() !== 0) throw new Error(this.error());
  }

  reset() { this.w.hoist_reset(); }

  // Puts one of a port's devices in, by its number, or (-1) leaves it empty.
  plug(port, device) { this.w.hoist_port_connect(port, device); }

  // Runs one frame with the controllers' `input` ({ number, buttons (a mask),
  // axes }), after changing discs if `media` says to (a disc's number from 0,
  // or -1 to open the lid): true once it is done, false when the game waits
  // for disc sectors (supply them, then resume()). Throws if the game stops.
  runFrame({ input, media }) {
    if (media !== undefined) this.w.hoist_media_insert?.(media);
    for (const { number, buttons, axes } of input) {
      this.w.hoist_input_buttons(number, buttons);
      axes.forEach((v, i) => this.w.hoist_input_axis(number, i, v));
    }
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

  // The sector the drive is on its way to, or -1.
  mediaNext() {
    return this.w.hoist_media_next?.() ?? -1;
  }

  // Hands over whole sectors from `first`, of the disc in the drive.
  supplyMedia(first, bytes) {
    const p = this.w.hoist_media_buffer(bytes.length);
    this.bytes(p, bytes.length).set(bytes);
    this.w.hoist_media_supply(first);
  }

  // This frame's RGBA pixels, in the module's memory (valid until the next
  // frame): { pixels, width, height }.
  videoView() {
    const width = this.w.hoist_video_width(), height = this.w.hoist_video_height(), p = this.w.hoist_video();
    return { pixels: new Uint8Array(this.memory.buffer, p, width * height * 4), width, height };
  }

  // The width over the height at which to show the picture, whoever draws it.
  aspect() { return this.w.hoist_video_aspect(); }

  // Draw through the host's GPU at up to `level`: the level the module uses
  // (0 for modules that never do).
  gpu(level) { return this.w.hoist_gpu?.(level) ?? 0; }

  // Where the module writes its GPU work: { ptr, bytes } in its memory.
  gpuRing() { return { ptr: this.w.hoist_gpu_ring(), bytes: this.w.hoist_gpu_ring_len() }; }

  // The module's shaders (JSON), for its GPU work.
  gpuShaders() { return this.text(this.w.hoist_gpu_shaders(), this.w.hoist_gpu_shaders_len()); }

  // This frame's interleaved samples, in the module's memory (valid until
  // the next frame), or null if there are none.
  audioView() {
    const p = this.w.hoist_audio(), n = this.w.hoist_audio_frames() * this.info.audio.channels;
    return n ? new Float32Array(this.memory.buffer, p, n) : null;
  }

  // How hard each controller with motors shakes: { number, strengths (its
  // motors', 0 to 1) }.
  rumble() {
    const controllers = this.info.ports.flatMap((p) => p.devices).flatMap((d) => d.controllers);
    return controllers.filter((c) => c.motors.length)
      .map(({ number, motors }) => ({ number, strengths: motors.map((_, m) => this.w.hoist_rumble(number, m)) }));
  }

  // A copy of a save slot, or null if the slot is empty. The size comes
  // first here and below: in Game Boy modules built before 2026-12-23,
  // asking for it moves the clock's slot.
  save(slot) {
    const n = this.w.hoist_save_size(slot), p = this.w.hoist_save(slot);
    return n ? this.bytes(p, n).slice() : null;
  }

  loadSave(slot, data) {
    const n = this.w.hoist_save_size(slot), p = this.w.hoist_save(slot);
    this.bytes(p, n).set(data.subarray(0, n));
  }

  saveDirty(slot) { return this.w.hoist_save_dirty(slot) !== 0; }

  // A number that changes whenever the misses do, or null for modules
  // built before the export existed.
  missesVersion() {
    return this.w.hoist_misses_version ? this.w.hoist_misses_version() : null;
  }

  // Code that was not compiled and ran through the interpreter instead: the
  // module's misses document (builds learn from it), or null for modules
  // built before the export existed.
  misses() {
    if (!this.w.hoist_misses) return null;
    const p = this.w.hoist_misses(), n = this.w.hoist_misses_len();
    return n ? JSON.parse(this.text(p, n)) : null;
  }
}
