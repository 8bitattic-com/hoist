// The test host page: opens a game module and runs it.

const $ = (id) => document.getElementById(id);
const showStatus = (msg) => { $("status").textContent = msg; };

// The speed slider picks a multiple of normal speed; holding Tab runs as
// fast as possible.
const SPEEDS = [1, 2, 4, 8, 16, Infinity];
const speedLabel = (s) => (s === Infinity ? "Max" : `${s}x`);
const sliderSpeed = () => SPEEDS[+$("speed").value];

// The files of disc `n` (from 0), as the player is asked for them.
const discFiles = (media, n) => mediaDiscs(media)[n].map((f) => f.name).join(", ");

// Frames asked of the worker and not yet back, at most: enough to keep it
// busy while the page handles the last one.
const MAX_IN_FLIGHT = 3;

// One running module, in its worker (a RemoteGame).
class Session {
  static async start(game, discs) {
    const audio = await AudioOut.create(game.info.audio.sample_rate, game.info.audio.channels);
    return new Session(game, audio, discs);
  }

  constructor(game, audio, discs) {
    const { info } = game;
    this.game = game;
    this.audio = audio;
    game.onmessage = (msg) => this.message(msg);
    // The game's discs, if it has any: each a Disc once its files are open,
    // or null. While the worker waits for sectors, `loading` is set; it
    // waits too for the files of a disc put in before they are open
    // (`discOpened` ends the wait). `supplied` is the sector last asked for.
    this.discs = discs;
    this.loading = false;
    this.discOpened = null;
    this.supplied = -1;
    // The disc in the drive, as the worker last said, and a disc change
    // the player asked for, made before the next frame.
    this.disc = 0;
    this.pendingMedia = undefined;
    this.saves = new Saves(info);
    // Nothing runs until the worker has started the game.
    this.ready = false;
    // The players' input, shared with the worker for frames it runs on
    // its own (`auto`); `autoStopping` while it finishes those.
    this.input = SharedInput.create(info.ports);
    this.auto = false;
    this.autoStopping = false;
    game.post({
      type: "init", saves: this.saves.stored(), threads: RemoteGame.threads(), audio: audio.ring.shared, input: this.input.shared,
    });

    document.title = info.title;
    $("title").textContent = `${info.title} (${info.console}/${info.model})`;
    this.canvas = $("screen");
    this.canvas.width = info.video.width;
    this.canvas.height = info.video.height;
    this.canvas.style.aspectRatio = `${info.video.width} / ${info.video.height}`;
    this.ctx = this.canvas.getContext("2d");
    // The newest frame's picture, until it is drawn.
    this.image = null;

    this.players = info.ports.map((port, i) => new Controls(port, i, info.ports.length));
    // Play is always recorded, from power-on, so a problem can be replayed
    // by the next build. The recording is only kept if one happens. It
    // starts once the worker says what the saves were.
    this.recording = null;
    this.replay = null;
    this.issues = new Issues(info);
    // This session's misses (and pages, by pageKey) that were already
    // downloaded or cleared, and the module's misses as last sent.
    this.handedOver = new Set();
    this.handedOverPages = new Set();
    this.misses = null;
    this.showIssues();
    this.paused = false;
    this.turbo = false;
    this.rumbling = false;

    // Frame pacing: run frames at the module's rate, independent of the
    // display's refresh rate.
    this.frameMs = 1000 / info.video.fps;
    this.running = true;
    this.inFlight = 0;
    this.last = performance.now();
    this.owed = 0;
    this.frames = 0;
    this.reportAt = this.last;
    showStatus("Running. Click or press a key to enable sound.");
    requestAnimationFrame(this.tick);
  }

  stop() {
    this.running = false;
    this.saves.persist();
    this.audio.close();
    this.game.terminate();
  }

  get speed() { return this.turbo ? Infinity : sliderSpeed(); }

  tick = (now) => {
    if (!this.running) return;
    const speed = this.speed;
    if (!this.loading) this.owed += Math.min(now - this.last, 100) * (speed === Infinity ? 1 : speed);
    // Don't save up more than a few frames to catch up with.
    this.owed = Math.min(this.owed, MAX_IN_FLIGHT * this.frameMs * (speed === Infinity ? 1 : speed));
    this.last = now;
    this.input.write(this.players.map((c) => c.mask()), this.players.map((c) => c.axes()));
    this.pump();
    if (this.image) this.draw();
    if (now - this.reportAt > 1000) this.report(now, speed);
    requestAnimationFrame(this.tick);
  };

  // Keeps frames coming. At normal speed with sound playing, the worker
  // runs frames on its own, reading the players' input from shared memory,
  // so the sound card's clock sets the pace with no round trip through the
  // page: it keeps AUDIO_TARGET of sound queued (or, while the game makes
  // no sound, follows the clock). Otherwise the page asks for frames: by
  // the display's clock, through the time owed; at the fastest speed, as
  // fast as frames come; and for a replay, each with its recorded input.
  pump() {
    if (!this.running || !this.ready) return;
    const auto = !this.replay && !this.paused && this.speed === 1 && this.audio.running;
    if (auto !== this.auto) this.setAuto(auto);
    if (this.auto) {
      if (this.pendingMedia !== undefined) this.game.post({ type: "media", media: this.pendingMedia });
      this.pendingMedia = undefined;
      return;
    }
    if (this.autoStopping || this.loading) return;
    if (this.replay) {
      while (this.inFlight < MAX_IN_FLIGHT && !this.replay.done) {
        const tag = this.replay.frame;
        this.ask(this.replay.input(), tag);
      }
      return;
    }
    if (this.paused) return;
    const speed = this.speed;
    while (this.inFlight < MAX_IN_FLIGHT) {
      if (speed !== Infinity) {
        if (this.owed < this.frameMs) break;
        this.owed -= this.frameMs;
      }
      const input = {
        buttons: this.players.map((c) => c.mask()), axes: this.players.map((c) => c.axes()), media: this.pendingMedia,
      };
      this.pendingMedia = undefined;
      const tag = this.recording.frames;
      this.recording.push(input);
      // Frames asked for play no sound: only frames the worker runs on its
      // own, at normal speed, do.
      this.ask(input, tag);
    }
  }

  // Starts or stops the worker running frames on its own. Frames already
  // asked for run first; frames it runs are recorded as they come back,
  // numbered on from those.
  setAuto(on) {
    this.auto = on;
    if (on) {
      const rate = this.audio.context.sampleRate;
      const [target, most] = [AUDIO_TARGET, AUDIO_MOST].map((s) => Math.ceil(s * rate));
      this.game.post({ type: "auto", on: true, tag: this.recording.frames, target, most, frameMs: this.frameMs });
    } else {
      this.autoStopping = true;
      this.game.post({ type: "auto", on: false });
    }
  }

  // Asks for a frame with this input; `tag` is its number in the recording
  // (or replay).
  ask(input, tag) {
    this.inFlight++;
    this.game.post({ type: "frame", input, tag });
  }

  message(msg) {
    if (!this.running) return;
    switch (msg.type) {
      case "ready":
        this.recording = new Recording(this.game.info, this.startingSaves(msg.saves));
        this.disc = msg.disc;
        this.ready = true;
        this.pump();
        break;
      case "frame":
        this.frame(msg);
        break;
      case "autoOff":
        this.autoStopping = false;
        this.owed = 0;
        this.pump();
        break;
      case "media":
        this.supply(msg);
        break;
      case "misses":
        if (msg.doc) this.noteMisses(msg.doc);
        break;
      case "error":
        this.failed(msg);
        break;
    }
  }

  // What a frame made: its sound plays at once, its picture at the next
  // display frame.
  frame(msg) {
    if (msg.auto) this.recording?.push(msg.input);
    else this.inFlight--;
    this.frames++;
    for (const [slot, data] of msg.saves) this.saves.note(slot, data);
    const on = msg.rumble.some((s) => s > 0);
    if (on || this.rumbling) {
      this.rumbling = on;
      rumble(this.players, msg.rumble);
    }
    this.disc = msg.disc;
    const { width, height, data } = msg.video;
    this.image = new ImageData(data, width, height);
    const { replay } = this;
    if (replay) {
      if (replay.done && this.inFlight === 0) {
        this.recording = Recording.after(replay);
        this.replay = null;
        this.owed = 0;
        showStatus(`Replayed ${replay.doc.frames} frames. Play on from here.`);
      } else {
        const other = replay.doc.title === this.game.info.title ? "" : ` (recorded on ${replay.doc.title})`;
        showStatus(`Replaying${other}: frame ${replay.frame} of ${replay.doc.frames}.`);
      }
    }
    this.pump();
  }

  // The game stopped: keep what led to it.
  failed(msg) {
    this.running = false;
    this.saves.persist();
    if (msg.misses) this.noteMisses(msg.misses);
    const frame = msg.tag ?? (this.replay ? this.replay.frame - 1 : this.recording?.frames ?? 0);
    if (this.replay) this.replay.frame = frame + 1;
    const where = this.replay ? ` during replay at frame ${frame}` : "";
    if (this.recording || this.replay) this.keepRecording("error", msg.message, frame);
    showStatus(`Stopped${where}: ${msg.message}. The recording up to here is kept below.`);
  }

  // Each save slot as the game starts ([slot, bytes or null] pairs), by
  // slot number, for the recording.
  startingSaves(pairs) {
    const saves = [];
    for (const [slot, data] of pairs) saves[slot] = data && base64.encode(data);
    return Array.from(saves, (s) => s ?? null);
  }

  // Hands the worker the disc sectors its frame waits for: from the chunk
  // read already, or once it is read, or once the disc's files are open.
  async supply({ disc: n, first }) {
    this.loading = true;
    try {
      let disc = this.discs?.[n];
      if (!disc) {
        $("discButton").hidden = false;
        showStatus(`Open disc ${n + 1}'s files to carry on: ${discFiles(this.game.info.media, n)}.`);
        await new Promise((resolve) => { this.discOpened = resolve; });
        disc = this.discs[n];
      }
      // Asked again for what was just supplied: give the read a turn first.
      let chunk = first === this.supplied ? null : disc.take(first);
      while (!chunk) {
        await disc.ready(first);
        chunk = disc.take(first);
      }
      this.supplied = first;
      if (this.running) this.game.post({ type: "sectors", first: chunk.first, bytes: chunk.bytes });
    } catch (err) {
      this.running = false;
      showStatus(`Cannot read the disc: ${err.message}.`);
    } finally {
      this.loading = false;
    }
  }

  draw() {
    const { image } = this;
    this.image = null;
    if (this.canvas.width !== image.width || this.canvas.height !== image.height) {
      this.canvas.width = image.width;
      this.canvas.height = image.height;
    }
    this.ctx.putImageData(image, 0, 0);
  }

  // Lists the game's discs to put in, when it has several, showing which
  // is in.
  showDiscs() {
    const discs = this.discs ?? [];
    $("discPick").hidden = discs.length < 2;
    if (discs.length < 2) return;
    const select = $("discSelect");
    if (select.options.length !== discs.length + 1) {
      select.replaceChildren(...discs.map((_, i) => new Option(`Disc ${i + 1}`, i)), new Option("Lid open", -1));
    }
    select.value = this.pendingMedia ?? this.disc;
  }

  // Puts disc `n` in (from 0), or opens the lid (-1), before the next
  // frame. The module opens the lid a while first, as a player would.
  changeDisc(n) {
    if (n >= 0 && !this.discs[n]) {
      showStatus(`Open disc ${n + 1}'s files first: ${discFiles(this.game.info.media, n)}.`);
      $("discButton").hidden = false;
    } else if (this.replay) {
      showStatus("Change discs once the replay is done.");
    } else {
      this.pendingMedia = n;
    }
    this.showDiscs();
  }

  // The player opened more disc files: keeps the discs they make up.
  addDiscFiles(files) {
    const opened = Disc.open(this.game.info.media, files);
    const added = opened.flatMap((disc, i) => (disc && !this.discs[i] ? [i] : []));
    if (!added.length) {
      showStatus("Those are not the files of a disc that isn't open yet.");
      return;
    }
    for (const i of added) this.discs[i] = opened[i];
    showStatus(`Opened ${added.map((i) => `disc ${i + 1}`).join(", ")}.`);
    this.discOpened?.();
    this.discOpened = null;
  }

  // Once a second: show progress, store changed saves and ask for misses.
  report(now, speed) {
    // Times the sound ran dry since the last report.
    const dry = this.audio.ring.dry();
    const gaps = dry - (this.dry ?? dry);
    this.dry = dry;
    if (!this.replay && !this.paused) {
      const gapText = gaps > 0 ? ` Sound gaps: ${gaps}.` : "";
      showStatus(`Running at ${this.frames} fps${speed === 1 ? "" : ` (${speedLabel(speed)})`}.${gapText}`);
    }
    this.showDiscs();
    this.frames = 0;
    this.reportAt = now;
    this.saves.persist();
    if (!this.replay) this.game.post({ type: "misses" });
  }

  // Notes code the module ran through its interpreter (its misses
  // document). Code in ROM only needs its address. Code in RAM needs its
  // bytes: from the pages of it the module gives, or else from a replay, so
  // the session's recording is kept.
  noteMisses(doc) {
    this.misses = doc;
    const added = this.issues.noteMisses(doc.locations.filter((l) => !this.handedOver.has(l)));
    const pages = doc.pages?.filter((p) => !this.handedOverPages.has(pageKey(p)));
    if (pages) this.issues.notePages(pages);
    const ram = added.filter((l) => l.startsWith(RAM_SPACE)).map((l) => l.slice(RAM_SPACE.length));
    if (ram.length && !pages && this.recording) this.keepRecording("ram", `code in RAM at ${ram.join(" ")} was not compiled`);
    else if (added.length) this.showIssues();
  }

  // Empties the list once its files are downloaded (or thrown away). The
  // module still reports the misses this session already had: leave those
  // out, so only new ones come back.
  handOver() {
    this.issues.clear();
    this.handedOver = new Set(this.misses?.locations ?? []);
    this.handedOverPages = new Set((this.misses?.pages ?? []).map(pageKey));
    this.showIssues();
  }

  // Keeps the session's recording up to `frame`, noting what happened there.
  keepRecording(kind, detail, frame = this.recording?.frames ?? 0) {
    if (this.replay) {
      // A problem during a replay: keep the replay, cut where it got to.
      this.recording = Recording.upTo(this.replay);
      this.replay = null;
    }
    this.recording.issues.push({ frame, kind, detail });
    this.issues.keep(this.recording);
    this.showIssues();
  }

  // Lists the files for the next build, and the errors found.
  showIssues() {
    const { issues } = this;
    try {
      issues.persist();
    } catch {
      showStatus("Browser storage is full: download the files below now.");
    }
    $("issues").hidden = issues.empty;
    const files = [];
    if (issues.misses.size || issues.pages.size) {
      const ram = [...issues.misses].filter((l) => l.startsWith(RAM_SPACE)).length;
      const pages = issues.pages.size ? `, with ${issues.pages.size} pages of RAM code` : "";
      files.push(`${issues.missesName()}.json: ${issues.misses.size} instructions not compiled (${ram} in RAM)${pages}`);
    }
    for (const { name, doc } of issues.recordings) {
      const what = doc.issues.map((x) => x.kind === "error" ? "error" : "code in RAM").join(", ");
      files.push(`${name}.json: recording of ${doc.frames} frames, up to ${what}`);
    }
    const errors = issues.errors().map((x) => `${x.name}, frame ${x.frame}: ${x.detail}`);
    const fill = (id, lines) => $(id).replaceChildren(...lines.map((t) => {
      const li = document.createElement("li");
      li.textContent = t;
      return li;
    }));
    fill("issueFiles", files);
    fill("issueErrors", errors);
    $("issueErrorsBlock").hidden = errors.length === 0;
  }

  key(e, down) {
    if (e.code === "Tab") {
      e.preventDefault();
      this.turbo = down;
    } else if (down && e.code === "KeyP") {
      if (e.repeat) return;
      this.paused = !this.paused;
      showStatus(this.paused ? "Paused." : "");
    } else if (this.players[0]?.key(e.code, down)) {
      e.preventDefault();
    }
  }

  // Runs a recording from power-on at full speed, then carries on recording
  // from where it ends.
  async openReplay(file) {
    if (!this.running || !this.ready) {
      showStatus(this.running ? "The game is still starting." : "The game has stopped. Open the module again to replay.");
      return;
    }
    let replay;
    try {
      replay = new Replay(this.game.info, await file.text());
    } catch (err) {
      showStatus(`Cannot replay ${file.name}: ${err.message}.`);
      return;
    }
    const saves = replay.saves.flatMap((save, slot) =>
      (save && this.saves.slots.includes(slot) ? [[slot, base64.decode(save)]] : []));
    // Frames already asked for (or run on the worker's own) run first, on
    // the game as it was.
    if (this.auto) this.setAuto(false);
    this.game.post({ type: "reset", saves });
    this.recording = null;
    this.replay = replay;
    this.pump();
  }
}

let session = null;

// Picks a file from an <input type="file">, clearing it so the same file can
// be picked again.
const picked = (id, handle) => $(id).addEventListener("change", (e) => {
  const file = e.target.files[0];
  e.target.value = "";
  if (file) handle(file);
});

// A module whose game is on a disc waits here until its files are opened.
let waitingForDisc = null;

picked("file", async (file) => {
  session?.stop();
  session = null;
  waitingForDisc?.terminate();
  waitingForDisc = null;
  $("discButton").hidden = true;
  $("discPick").hidden = true;
  showStatus(`Loading ${file.name}…`);
  try {
    const game = await RemoteGame.load(await file.arrayBuffer());
    const { media } = game.info;
    if (media) {
      waitingForDisc = game;
      $("discButton").hidden = false;
      const count = mediaDiscs(media).length;
      const which = count > 1 ? `${count} discs: open the first's files (${discFiles(media, 0)}), and the others' if you have them`
        : `a disc: open its files (${discFiles(media, 0)})`;
      showStatus(`${game.info.title} is on ${which}.`);
      return;
    }
    session = await Session.start(game, null);
  } catch (err) {
    showStatus(`Cannot start ${file.name}: ${err.message}.`);
  }
});

$("disc").addEventListener("change", async (e) => {
  // Copied first: clearing the input empties its live FileList.
  const files = [...e.target.files];
  e.target.value = "";
  if (!files.length) return;
  if (session?.discs) {
    session.addDiscFiles(files);
    return;
  }
  const game = waitingForDisc;
  if (!game) return;
  const discs = Disc.open(game.info.media, files);
  if (!discs[0]) {
    showStatus(`Cannot start without the first disc's files: ${discFiles(game.info.media, 0)}.`);
    return;
  }
  waitingForDisc = null;
  try {
    session = await Session.start(game, discs);
  } catch (err) {
    showStatus(`Cannot start ${game.info.title}: ${err.message}.`);
  }
});

$("discSelect").addEventListener("change", (e) => session?.changeDisc(+e.target.value));

picked("replay", (file) => {
  if (session) session.openReplay(file);
  else showStatus("Open a game module first.");
});

$("issuesDownload").addEventListener("click", () => {
  if (!session) return;
  session.issues.download();
  session.handOver();
  showStatus(`Downloaded, and the list is cleared. Put the files in recordings/${session.game.info.console}/<library id>/; the next hoist build learns from them.`);
});
$("issuesClear").addEventListener("click", () => session?.handOver());

const onSpeed = () => { $("speedValue").textContent = speedLabel(sliderSpeed()); };
$("speed").addEventListener("input", onSpeed);
onSpeed();

window.addEventListener("keydown", (e) => {
  if (e.code === "KeyF" && !e.repeat) $("screen").requestFullscreen?.();
  else session?.key(e, true);
});
window.addEventListener("keyup", (e) => session?.key(e, false));
window.addEventListener("beforeunload", () => session?.saves.persist());
