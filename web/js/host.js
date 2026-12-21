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

// One running module.
class Session {
  static start(game, discs) {
    const audio = new AudioOut(game.info.audio.sample_rate, game.info.audio.channels);
    return new Session(game, audio, discs);
  }

  constructor(game, audio, discs) {
    const { info } = game;
    this.game = game;
    this.audio = audio;
    // The game's discs, if it has any: each a Disc once its files are open,
    // or null. While sectors are read, `loading` holds the read and the
    // frame waits (`midFrame`) to carry on; it waits too for the files of a
    // disc put in before they are open (`discOpened` ends the wait).
    this.discs = discs;
    this.loading = null;
    this.discOpened = null;
    this.midFrame = false;
    // A disc change the player asked for, made before the next frame.
    this.pendingMedia = undefined;
    this.showDiscs();
    this.saves = new Saves(game);
    this.saves.restore();
    game.init();

    document.title = info.title;
    $("title").textContent = `${info.title} (${info.console}/${info.model})`;
    this.canvas = $("screen");
    this.canvas.width = info.video.width;
    this.canvas.height = info.video.height;
    this.canvas.style.aspectRatio = `${info.video.width} / ${info.video.height}`;
    this.ctx = this.canvas.getContext("2d");

    this.players = info.ports.map((port, i) => new Controls(port, i, info.ports.length));
    // Play is always recorded, from power-on, so a problem can be replayed
    // by the next build. The recording is only kept if one happens.
    this.recording = new Recording(info, this.startingSaves());
    this.replay = null;
    this.issues = new Issues(info);
    // This session's misses (and pages, by pageKey) that were already
    // downloaded or cleared.
    this.handedOver = new Set();
    this.handedOverPages = new Set();
    this.showIssues();
    this.paused = false;
    this.turbo = false;
    // Whether the last frame made sound, so the sound card can set the pace.
    this.sounding = true;
    this.rumbling = false;

    // Frame pacing: run frames at the module's rate, independent of the
    // display's refresh rate.
    this.frameMs = 1000 / info.video.fps;
    this.running = true;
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
  }

  tick = (now) => {
    if (!this.running) return;
    if (this.loading) {
      this.last = now;
      requestAnimationFrame(this.tick);
      return;
    }
    const speed = this.turbo ? Infinity : sliderSpeed();
    this.owed += Math.min(now - this.last, 100) * (speed === Infinity ? 1e6 : speed);
    this.last = now;
    // At normal speed with sound playing, the sound card's clock sets the
    // pace: run frames while less than AUDIO_TARGET of sound is queued.
    // Otherwise (or while the game makes no sound) the display's clock
    // does, through the time owed.
    const byAudio = speed === 1 && this.audio.running && this.sounding;
    const due = () => (byAudio ? this.audio.queued < AUDIO_TARGET : this.owed >= this.frameMs);
    // Leave some of each display frame for drawing and the browser.
    const deadline = now + 12;
    let ran = false;
    try {
      if (this.replay) ran = this.runReplay(deadline);
      while (!this.replay && !this.paused && !this.loading && due()) {
        if (ran && performance.now() > deadline) {
          // Behind: carry the time owed over, unless too far behind to
          // catch up (a slow machine, or a long stall).
          if (this.owed > 4 * this.frameMs) this.owed = 0;
          break;
        }
        if (!this.step(speed === 1)) break;
        this.owed = Math.max(0, this.owed - this.frameMs);
        ran = true;
        this.frames++;
      }
    } catch (err) {
      this.running = false;
      this.saves.persist();
      const where = this.replay ? ` during replay at frame ${this.replay.frame - 1}` : "";
      this.checkMisses();
      this.keepRecording("error", err.message);
      showStatus(`Stopped${where}: ${err.message}. The recording up to here is kept below.`);
      return;
    }
    if (ran) this.draw();
    if (now - this.reportAt > 1000) this.report(now, speed);
    requestAnimationFrame(this.tick);
  };

  // Runs a frame (or the rest of one that waited for the disc). Returns
  // false while the frame waits for sectors.
  step(sound) {
    let done;
    if (this.midFrame) {
      done = this.game.resume();
    } else {
      const input = {
        buttons: this.players.map((c) => c.mask()), axes: this.players.map((c) => c.axes()), media: this.pendingMedia,
      };
      this.pendingMedia = undefined;
      this.recording.push(input);
      done = this.game.runFrame(input);
    }
    if (!this.waited(done)) return false;
    if (sound) {
      // Sound is muted when running faster than normal.
      const pcm = this.game.audio();
      this.sounding = pcm?.length > 0;
      if (this.sounding) this.audio.play(pcm);
    }
    return true;
  }

  // Replays as many frames as fit before the deadline, at any speed.
  runReplay(deadline) {
    const { replay } = this;
    let ran = false;
    while (!replay.done && !this.loading && performance.now() < deadline) {
      const done = this.midFrame ? this.game.resume() : this.game.runFrame(replay.input());
      if (!this.waited(done)) break;
      ran = true;
    }
    const { doc } = replay;
    if (replay.done) {
      this.recording = Recording.after(replay);
      this.replay = null;
      this.owed = 0;
      showStatus(`Replayed ${doc.frames} frames. Play on from here.`);
    } else {
      const other = doc.title === this.game.info.title ? "" : ` (recorded on ${doc.title})`;
      showStatus(`Replaying${other}: frame ${replay.frame} of ${doc.frames}.`);
    }
    return ran;
  }

  // After running (part of) a frame: whether it is done. While it waits for
  // disc sectors that are already read, supplies them and carries on; else
  // starts reading them, and the frame waits.
  waited(done) {
    let supplied = -1;
    while (!done) {
      const n = this.game.mediaDisc();
      const disc = this.discs?.[n];
      if (!disc) {
        // A disc whose files are not open yet: wait for them.
        this.midFrame = true;
        this.loading = new Promise((resolve) => { this.discOpened = resolve; }).then(() => {
          this.loading = null;
        });
        $("discButton").hidden = false;
        showStatus(`Open disc ${n + 1}'s files to carry on: ${discFiles(this.game.info.media, n)}.`);
        return false;
      }
      const { first } = this.game.mediaWanted();
      const chunk = first === supplied ? null : disc.take(first);
      if (!chunk) {
        this.midFrame = true;
        this.loading = disc.ready(first).then(() => {
          this.loading = null;
        }, (err) => {
          this.running = false;
          showStatus(`Cannot read the disc: ${err.message}.`);
        });
        return false;
      }
      this.game.supplyMedia(chunk.first, chunk.bytes);
      supplied = first;
      done = this.game.resume();
    }
    this.midFrame = false;
    return true;
  }

  draw() {
    const strengths = this.game.rumble();
    const on = strengths.some((s) => s > 0);
    if (on || this.rumbling) {
      this.rumbling = on;
      rumble(this.players, strengths);
    }
    const image = this.game.video();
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
    select.value = this.pendingMedia ?? this.game.mediaDisc();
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

  // Once a second: show progress, store changed saves and note misses.
  report(now, speed) {
    if (!this.replay && !this.paused) {
      showStatus(`Running at ${this.frames} fps${speed === 1 ? "" : ` (${speedLabel(speed)})`}.`);
    }
    this.showDiscs();
    this.frames = 0;
    this.reportAt = now;
    this.saves.persist();
    if (!this.replay) this.checkMisses();
  }

  // Each save slot as the game starts, for the recording.
  startingSaves() {
    const saves = [];
    for (const slot of this.saves.slots) {
      const save = this.game.save(slot);
      saves[slot] = save && base64.encode(save);
    }
    return Array.from(saves, (s) => s ?? null);
  }

  // Notes code the module ran through its interpreter. Code in ROM only
  // needs its address. Code in RAM needs its bytes: from the pages of it the
  // module gives, or else from a replay, so the session's recording is kept.
  checkMisses() {
    // Only fetch the misses (with their pages) when they have changed.
    const version = this.game.missesVersion();
    if (version !== null && version === this.missesSeen) return;
    this.missesSeen = version;
    const doc = this.game.misses();
    if (!doc) return;
    const added = this.issues.noteMisses(doc.locations.filter((l) => !this.handedOver.has(l)));
    const pages = doc.pages?.filter((p) => !this.handedOverPages.has(pageKey(p)));
    if (pages) this.issues.notePages(pages);
    const ram = added.filter((l) => l.startsWith(RAM_SPACE)).map((l) => l.slice(RAM_SPACE.length));
    if (ram.length && !pages) this.keepRecording("ram", `code in RAM at ${ram.join(" ")} was not compiled`);
    else if (added.length) this.showIssues();
  }

  // Empties the list once its files are downloaded (or thrown away). The
  // module still reports the misses this session already had: leave those
  // out, so only new ones come back.
  handOver() {
    this.issues.clear();
    const doc = this.game.misses();
    this.handedOver = new Set(doc?.locations ?? []);
    this.handedOverPages = new Set((doc?.pages ?? []).map(pageKey));
    this.showIssues();
  }

  // Keeps the session's recording up to now, noting what happened.
  keepRecording(kind, detail) {
    if (this.replay) {
      // A problem during a replay: keep the replay, cut where it got to.
      this.recording = Recording.upTo(this.replay);
      this.replay = null;
    }
    this.recording.issues.push({ frame: this.recording.frames, kind, detail });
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
    if (!this.running) {
      showStatus("The game has stopped. Open the module again to replay.");
      return;
    }
    let replay;
    try {
      replay = new Replay(this.game.info, await file.text());
    } catch (err) {
      showStatus(`Cannot replay ${file.name}: ${err.message}.`);
      return;
    }
    replay.saves.forEach((save, slot) => {
      if (save && this.saves.slots.includes(slot)) this.game.loadSave(slot, base64.decode(save));
    });
    this.game.reset();
    this.midFrame = false;
    this.recording = null;
    this.replay = replay;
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
  waitingForDisc = null;
  $("discButton").hidden = true;
  $("discPick").hidden = true;
  showStatus(`Loading ${file.name}…`);
  try {
    const game = await GameModule.load(await file.arrayBuffer());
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
    session = Session.start(game, null);
  } catch (err) {
    showStatus(`Cannot start ${file.name}: ${err.message}.`);
  }
});

$("disc").addEventListener("change", (e) => {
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
  session = Session.start(game, discs);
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
