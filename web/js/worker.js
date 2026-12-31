// The game module runs in a Web Worker, so that the page (sound, storage,
// the browser's own work) and the game never wait for each other. The page
// asks for frames, each with its input, and the worker sends back what each
// made; pictures go straight to the screen's worker (screen.js). The module's helper threads run in workers of their own,
// which the page starts when the module asks, on the module's shared
// memory. Workers are made from source (the scripts' own functions), so
// the page needs no worker files beside it.

// The worker's side. Self-contained: it runs from its own source text.
function hoistWorker() {
  let game = null;
  let slots = [];
  // The page's audio ring, which frames with sound write to, the players'
  // input as the page last wrote it (SharedInput), and the screen's port
  // with the frames shared with it (FrameShare).
  let ring = null;
  let input = null;
  let screen = null;
  let frames = null;
  // The GPU level the module draws at, and whether the screen checks its
  // GPU's pictures against the module's own (so wants those too).
  let gpuLevel = 0;
  let check = false;
  // Running frames on its own (see "auto"): the next frame's number, how
  // much sound to keep queued (in frames), when the next is due by the
  // clock while the game is silent.
  let auto = null;
  let autoTimer = null;
  let sounding = false;
  // A disc change for the next frame, whichever way that is run.
  let media;
  // Messages waiting their turn while a frame waits for disc sectors.
  const queue = [];
  let waiting = false;
  // The frame being run, and whether the game has stopped.
  let current = null;
  let stopped = false;
  // The misses version last sent, so only changes are.
  let missesSent;

  const changedMisses = () => {
    const version = game.missesVersion();
    if (version !== null && version === missesSent) return null;
    missesSent = version;
    return game.misses();
  };

  // After running (part of) the current frame: asks for the disc sectors
  // it waits for, or sends what the frame made.
  const ran = (done) => {
    if (!done) {
      waiting = true;
      postMessage({ type: "media", tag: current.tag, disc: game.mediaDisc(), ...game.mediaWanted() });
      return;
    }
    const req = current;
    current = null;
    const out = { type: "frame", tag: req.tag, aspect: game.aspect(), rumble: game.rumble(), disc: game.mediaDisc(), seeking: game.mediaNext(), saves: [] };
    for (const slot of slots) {
      if (!game.saveDirty(slot)) continue;
      const data = game.save(slot);
      if (data) out.saves.push([slot, data]);
    }
    // Only frames run on its own play sound.
    if (req.auto) {
      out.auto = true;
      const samples = game.audioView();
      if (samples) ring.write(samples);
      sounding = samples?.length > 0;
    }
    // The picture: shared with the screen, unless the module drew it on the
    // GPU (when it is shared only to check that against).
    if (gpuLevel === 0 || check) {
      const { pixels, width, height } = game.videoView();
      if (!frames?.fits(pixels.length)) {
        // Room for a frame four times this one's size, so a change of
        // resolution rarely needs another.
        frames = FrameShare.create(pixels.length * 4, frames?.frames);
        screen.postMessage({ type: "share", share: frames.buffer });
      }
      frames.write(pixels, width, height);
    }
    postMessage(out);
  };

  const fail = (err) => {
    stopped = true;
    // After a crash the error is only "unreachable": what was printed says why.
    const why = game.printed.filter((l) => l && !l.startsWith("note:")).join(" ");
    postMessage({ type: "error", message: why || err.message, tag: current?.tag });
    // On their own, as a crashed module may not be able to say.
    try {
      postMessage({ type: "misses", doc: game.misses() });
    } catch (e) {
      console.error(`no misses after the crash: ${e.message}`);
    }
  };

  const takeMedia = () => {
    const taken = media;
    media = undefined;
    return taken;
  };

  const handle = (msg) => {
    switch (msg.type) {
      case "init":
        ring = new AudioRing(msg.audio);
        input = new SharedInput(msg.input);
        screen = msg.screen;
        // Checking needs the module's own pictures too (PIXELS_TOO).
        gpuLevel = msg.gpu ? game.gpu(msg.gpu | (msg.check ? 0x100 : 0)) : 0;
        check = msg.check && gpuLevel > 0;
        if (gpuLevel > 0) {
          screen.postMessage({
            type: "gpu", memory: game.memory, ring: game.gpuRing(), shaders: game.gpuShaders(), check,
          });
        }
        for (const [slot, data] of msg.saves) game.loadSave(slot, data);
        game.setThreads(msg.threads);
        game.init();
        postMessage({ type: "ready", aspect: game.aspect(), disc: game.mediaDisc(), gpu: gpuLevel });
        break;
      case "frame":
        current = msg;
        media = msg.media ?? media;
        ran(game.runFrame({ input: msg.input, media: takeMedia() }));
        break;
      case "misses":
        postMessage({ type: "misses", doc: changedMisses() });
        break;
      // Run frames on its own with the players' input as it is, keeping
      // between `target` and `most` frames of sound queued (or, while the
      // game is silent, a frame every `frameMs`), numbering them from
      // `tag`; or stop, and say so once every frame run is sent.
      case "auto":
        if (msg.on) {
          auto = {
            tag: msg.tag, least: msg.target, target: msg.target, most: msg.most, frameMs: msg.frameMs,
            due: performance.now(), dry: ring.dry(), calm: performance.now(),
          };
          sounding = true;
        } else {
          auto = null;
          postMessage({ type: "autoOff" });
        }
        break;
      case "media":
        media = msg.media;
        break;
      case "plug":
        game.plug(msg.port, msg.device);
        break;
    }
  };

  // The next frame of running on its own, when it is due.
  const autoStep = () => {
    autoTimer = null;
    if (!auto || waiting || stopped || current || queue.length) return;
    const now = performance.now();
    // The sound ran dry (a frame took longer than the queue lasted): keep
    // more queued. After a while without, come back down a step.
    const dry = ring.dry();
    if (dry !== auto.dry) {
      auto.dry = dry;
      auto.target = Math.min(auto.most, auto.target + auto.least / 4);
      auto.calm = now;
    } else if (now - auto.calm > 5000 && auto.target > auto.least) {
      auto.target = Math.max(auto.least, auto.target - auto.least / 8);
      auto.calm = now;
    }
    if (sounding ? ring.queued() >= auto.target : now < auto.due) {
      autoTimer = setTimeout(autoStep, sounding ? 2 : auto.due - now);
      return;
    }
    // By the clock: on schedule, without saving up more than a few frames.
    auto.due = Math.max(auto.due, now - 3 * auto.frameMs) + auto.frameMs;
    const frameInput = { input: input.read(), media: takeMedia() };
    current = { tag: auto.tag++, auto: true };
    try {
      ran(game.runFrame(frameInput));
    } catch (err) {
      fail(err);
    }
    schedule();
  };

  // By a message: a timer that keeps setting itself waits 4 ms at least,
  // which a game that takes most of a frame's time hasn't got.
  const soon = new MessageChannel();
  soon.port1.onmessage = autoStep;
  const schedule = () => {
    if (!auto || autoTimer) return;
    autoTimer = true;
    soon.port2.postMessage(null);
  };

  const drain = () => {
    while (!waiting && !stopped && queue.length) {
      try {
        handle(queue.shift());
      } catch (err) {
        fail(err);
      }
    }
    schedule();
  };

  onmessage = ({ data: msg }) => {
    if (msg.type === "load") {
      // Helper threads' workers are started by the page, which is never
      // blocked, so they start even while this worker waits on them.
      const spawn = (module, memory, tid, arg) => postMessage({ type: "spawn", module, memory, tid, arg });
      GameModule.load(msg.bytes, spawn).then((g) => {
        game = g;
        slots = g.info.saves.map((s) => s.slot);
        postMessage({ type: "loaded", info: g.info, packed: g.packed });
      }, (err) => postMessage({ type: "error", message: err.message }));
      return;
    }
    if (msg.type === "sectors") {
      if (stopped) return;
      waiting = false;
      try {
        game.supplyMedia(msg.first, msg.bytes);
        ran(game.resume());
      } catch (err) {
        fail(err);
      }
    } else {
      queue.push(msg);
    }
    drain();
  };
}

// The page's side: a module running in its worker. `onmessage` gets what
// the worker sends.
class RemoteGame {
  // Starts a worker and loads the module's bytes (an ArrayBuffer, handed over) into it.
  static load(bytes) {
    const source = `"use strict";\nconst ABI_VERSION = ${ABI_VERSION};\n${moduleMemory}\n${moduleImports}\n${GameModule}\n${AudioRing}\n${SharedInput}\n${FrameShare}\n(${hoistWorker})();\n`;
    const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
    const worker = new Worker(url);
    return new Promise((resolve, reject) => {
      const failed = (message) => {
        URL.revokeObjectURL(url);
        worker.terminate();
        reject(new Error(message));
      };
      worker.onerror = (e) => failed(e.message || "the game's worker did not start");
      worker.onmessage = ({ data }) => {
        if (data.type === "error") return failed(data.message);
        URL.revokeObjectURL(url);
        resolve(new RemoteGame(worker, data));
      };
      worker.postMessage({ type: "load", bytes }, [bytes]);
    });
  }

  constructor(worker, { info, packed }) {
    this.worker = worker;
    this.info = info;
    this.packed = packed;
    this.onmessage = null;
    this.helpers = [];
    worker.onmessage = ({ data }) => (data.type === "spawn" ? this.spawn(data) : this.onmessage?.(data));
    worker.onerror = (e) => this.onmessage?.({ type: "error", message: e.message || "the game's worker failed" });
  }

  // How many threads to ask the module for, its own included: one per
  // core, leaving one for the page and the browser.
  static threads() {
    return Math.max(1, Math.min((navigator.hardwareConcurrency || 2) - 1, 8));
  }

  // Starts a helper thread's worker for the module.
  spawn({ module, memory, tid, arg }) {
    if (!RemoteGame.helperUrl) {
      const source = `"use strict";\n${moduleImports}\n(${hoistHelper})();\n`;
      RemoteGame.helperUrl = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
    }
    const helper = new Worker(RemoteGame.helperUrl);
    helper.onerror = (e) => this.onmessage?.({ type: "error", message: `a helper thread stopped: ${e.message}` });
    helper.postMessage({ module, memory, tid, arg });
    this.helpers.push(helper);
  }

  post(msg, transfer = []) { this.worker.postMessage(msg, transfer); }

  terminate() {
    this.worker.terminate();
    for (const helper of this.helpers) helper.terminate();
  }
}

// The players' input in shared memory: the page writes each controller's
// buttons and axes as they change, and the worker reads them for each
// frame it runs on its own. Self-contained: the worker runs it from its
// source text.
class SharedInput {
  static create(ports) {
    // Every controller there can be, and how many axes each can have.
    const axes = new Map();
    for (const c of ports.flatMap((p) => p.devices).flatMap((d) => d.controllers)) {
      axes.set(c.number, Math.max(axes.get(c.number) ?? 0, c.axes.length));
    }
    const words = [...axes.values()].reduce((n, count) => n + 1 + count, 0);
    return new SharedInput({ buffer: new SharedArrayBuffer(words * 4), axes });
  }

  constructor(shared) {
    this.shared = shared;
    this.view = new Int32Array(shared.buffer);
    // Each controller's place in it: its buttons, then its axes.
    let at = 0;
    this.places = [...shared.axes].map(([number, axes]) => {
      const place = { number, at, axes };
      at += 1 + axes;
      return place;
    });
  }

  // `input` as GameModule.runFrame takes it. Nothing is held on a controller
  // it leaves out.
  write(input) {
    for (const { number, at, axes } of this.places) {
      const c = input.find((c) => c.number === number);
      Atomics.store(this.view, at, c?.buttons ?? 0);
      for (let i = 0; i < axes; i++) Atomics.store(this.view, at + 1 + i, c?.axes[i] ?? 0);
    }
  }

  read() {
    const load = (i) => Atomics.load(this.view, i);
    return this.places.map(({ number, at, axes }) => ({
      number, buttons: load(at), axes: Array.from({ length: axes }, (_, i) => load(at + 1 + i)),
    }));
  }
}
