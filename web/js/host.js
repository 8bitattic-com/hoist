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

// `?gpu=0` keeps modules off the GPU; `?check` has the screen compare the
// pictures a module draws on the GPU with the ones it makes itself.
const params = new URLSearchParams(location.search);

// The screen, for the page's lifetime: `?screen=webgl2` (or `webgpu`, `2d`)
// tries that backend first.
const screen = $("screen").transferControlToOffscreen
  ? new Screen($("screen"), params.get("screen"))
  : null;
if (screen) screen.onbackend = () => session?.showTitle();
else showStatus("This browser can't draw from a worker (OffscreenCanvas): use a current Chrome, Edge, Firefox or Safari.");

// Frames asked of the worker and not yet back, at most: enough to keep it
// busy while the page handles the last one.
const MAX_IN_FLIGHT = 3;

// One running module, in its worker (a RemoteGame).
class Session {
  // `kept` is what earlier visits stored: the game's saves, and its issues.
  constructor(game, audio, { discs = null, ahead = null }, gpu, kept) {
    const { info } = game;
    this.game = game;
    this.audio = audio;
    game.onmessage = (msg) => this.message(msg);
    // The game's discs, if it has any: each a Disc once its files are open,
    // or null. While the worker waits for sectors, `loading` is set; it
    // waits too for the files of a disc put in before they are open
    // (`discOpened` ends the wait). `supplied` is the sector last asked for.
    this.discs = discs;
    // What loads them ahead of the game (LoadAhead), if it can be.
    this.ahead = ahead;
    ahead?.start();
    this.loading = false;
    this.discOpened = null;
    this.supplied = -1;
    // When the wait for the disc began, if the worker waits for a read.
    this.waitingSince = null;
    // The waits long enough to be heard.
    this.waited = { count: 0, ms: 0, longest: 0 };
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
    const port = screen.connect();
    game.post({
      type: "init", saves: kept.saves, threads: RemoteGame.threads(), audio: audio.ring.shared,
      input: this.input.shared, screen: port, gpu, check: params.has("check"),
    }, [port]);
    // The GPU level the module draws at, once it says.
    this.gpu = 0;

    document.title = info.title;
    this.showTitle();

    // The device in each port, by its number there, and the players'
    // controllers.
    this.devices = info.ports.map(() => 0);
    this.players = [];
    this.seat();
    this.showPorts();
    // The number of the next frame to run, from power-on.
    this.next = 0;
    this.issues = new Issues(info, kept.issues);
    this.reads = new Reads(info);
    $("readsDownload").hidden = !info.media;
    // Whether the last try stored the saves, and the issues.
    this.stored = { saves: true, issues: true };
    // This session's misses (and pages, by pageKey) that were already
    // cleared, and the module's misses as last sent.
    this.handedOver = new Set();
    this.handedOverPages = new Map();
    this.misses = null;
    this.showIssues();
    this.showDiscs();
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

  // Gives each controller there is a player.
  seat() {
    for (const controls of this.players) controls.close();
    const controllers = pluggedIn(this.game.info.ports, this.devices);
    this.players = controllers.map((c, i) => new Controls(c, i, controllers.length));
  }

  // Lets the player choose what is in each port that takes several devices.
  showPorts() {
    $("ports").replaceChildren(...this.game.info.ports.flatMap(({ devices }, port) => {
      if (devices.length < 2) return [];
      const select = document.createElement("select");
      select.append(...devices.map((d, i) => new Option(d.device, i)), new Option("empty", -1));
      select.addEventListener("change", () => {
        this.devices[port] = +select.value;
        this.game.post({ type: "plug", port, device: this.devices[port] });
        this.seat();
      });
      const label = document.createElement("label");
      label.append(`Port ${port + 1} `, select);
      return [label];
    }));
  }

  showTitle() {
    const { info } = this.game;
    const level = this.gpu ? ` level ${this.gpu}` : "";
    const drawn = screen?.backend ? `, ${screen.backend}${level}` : "";
    $("title").textContent = `${info.title} (${info.console}/${info.model}${drawn})`;
  }

  // Stores changed saves. Returns whether they are stored.
  async store() {
    this.stored.saves = await this.saves.persist();
    this.showStorage();
    return this.stored.saves;
  }

  // While the browser doesn't store the saves, or the files for the next
  // build, the page says so.
  showStorage() {
    if (session !== this) return;
    const { saves, issues } = this.stored;
    $("storage").textContent = saves ? "The browser didn't store the files below, perhaps for lack of room: download them, or closing this tab loses what is new in them."
      : "The browser didn't store this game's latest save, perhaps for lack of room. The page keeps trying: until it can, closing this tab loses it.";
    $("storage").hidden = saves && issues;
  }

  stop() {
    this.running = false;
    this.store();
    this.ahead?.stop();
    for (const disc of this.discs ?? []) disc?.only([]);
    for (const controls of this.players) controls.close();
    this.audio.close();
    this.game.onmessage = null;
    this.game.terminate();
  }

  // Whether no frames should run: a tab out of sight is paused too.
  get idle() { return this.paused || document.hidden; }

  get speed() { return this.turbo ? Infinity : sliderSpeed(); }

  tick = (now) => {
    if (!this.running) return;
    // First, so that no error below ends the loop.
    requestAnimationFrame(this.tick);
    const speed = this.speed;
    if (!this.loading) this.owed += Math.min(now - this.last, 100) * (speed === Infinity ? 1 : speed);
    // Don't save up more than a few frames to catch up with.
    this.owed = Math.min(this.owed, MAX_IN_FLIGHT * this.frameMs * (speed === Infinity ? 1 : speed));
    this.last = now;
    this.input.write(this.players.map((c) => c.input()));
    this.pump();
    if (now - this.reportAt > 1000) this.report(now, speed);
  };

  // Keeps frames coming. At normal speed with sound playing, the worker
  // runs frames on its own, reading the players' input from shared memory,
  // so the sound card's clock sets the pace with no round trip through the
  // page: it keeps AUDIO_TARGET of sound queued (or, while the game makes
  // no sound, follows the clock). Otherwise the page asks for frames: by
  // the display's clock, through the time owed, or at the fastest speed,
  // as fast as frames come.
  pump() {
    if (!this.running || !this.ready) return;
    const auto = !this.idle && this.speed === 1 && this.audio.running;
    if (auto !== this.auto) this.setAuto(auto);
    if (this.auto) {
      if (this.pendingMedia !== undefined) this.game.post({ type: "media", media: this.pendingMedia });
      this.pendingMedia = undefined;
      return;
    }
    if (this.autoStopping || this.loading || this.idle) return;
    const speed = this.speed;
    while (this.inFlight < MAX_IN_FLIGHT) {
      if (speed !== Infinity) {
        if (this.owed < this.frameMs) break;
        this.owed -= this.frameMs;
      }
      // Frames asked for play no sound: only frames the worker runs on its
      // own, at normal speed, do.
      this.ask(this.players.map((c) => c.input()), this.pendingMedia);
      this.pendingMedia = undefined;
    }
  }

  // Starts or stops the worker running frames on its own. Frames already
  // asked for run first; frames it runs are numbered on from those.
  setAuto(on) {
    this.auto = on;
    if (on) {
      const rate = this.audio.context.sampleRate;
      const [target, most] = [AUDIO_TARGET, AUDIO_MOST].map((s) => Math.ceil(s * rate));
      this.game.post({ type: "auto", on: true, tag: this.next, target, most, frameMs: this.frameMs });
    } else {
      this.autoStopping = true;
      this.game.post({ type: "auto", on: false });
    }
  }

  // Asks for a frame with this input, after this disc change (if any),
  // numbered by its `tag`.
  ask(input, media) {
    this.inFlight++;
    this.game.post({ type: "frame", input, media, tag: this.next++ });
  }

  message(msg) {
    // A game that crashed still sends its last misses.
    if (!this.running && msg.type !== "misses") return;
    switch (msg.type) {
      case "ready":
        screen.shape(msg.aspect);
        this.disc = msg.disc;
        this.gpu = msg.gpu;
        this.showTitle();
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

  // What a frame made, beside its sound and picture, which went to the
  // audio ring and the screen.
  frame(msg) {
    if (msg.auto) this.next = msg.tag + 1;
    else this.inFlight--;
    this.frames++;
    screen.shape(msg.aspect);
    for (const [slot, data] of msg.saves) this.saves.note(slot, data);
    const on = msg.rumble.some((c) => c.strengths.some((s) => s > 0));
    if (on || this.rumbling) {
      this.rumbling = on;
      rumble(this.players, msg.rumble);
    }
    this.disc = msg.disc;
    // Loads what the game will ask for once the drive is there.
    if (msg.seeking >= 0) {
      this.discs?.[msg.disc]?.want(msg.seeking);
      this.ahead?.at(msg.disc, msg.seeking);
    }
    // The once-a-second report waits until the tab is seen again.
    if (document.hidden) this.store();
    this.pump();
  }

  // The game stopped.
  failed(msg) {
    this.running = false;
    this.store();
    const where = msg.tag === undefined ? "" : ` at frame ${msg.tag}`;
    showStatus(`Stopped${where}: ${msg.message}.`);
  }

  // Hands the worker the disc sectors its frame waits for: from the chunk
  // read already, or once it is read, or once the disc's files are open.
  // Only those it asks for, so that `reads` has all it reads.
  async supply({ tag, disc: n, first, count }) {
    this.loading = true;
    try {
      let disc = this.discs?.[n];
      if (!disc) {
        showStatus(`Open disc ${n + 1}'s files to carry on: ${discFiles(this.game.info.media, n)}.`);
        await new Promise((resolve) => { this.discOpened = resolve; });
        disc = this.discs[n];
      }
      // Asked again for what was just supplied: give the read a turn first.
      let bytes = first === this.supplied ? null : disc.take(first, count);
      this.waitingSince = performance.now();
      while (!bytes) {
        await disc.ready(first);
        bytes = disc.take(first, count);
      }
      this.noteWait(performance.now() - this.waitingSince);
      this.ahead?.at(n, first);
      this.supplied = first;
      this.reads.note(tag, n, first, bytes.length / disc.sectorSize);
      if (this.running) this.game.post({ type: "sectors", first, bytes }, [bytes.buffer]);
    } catch (err) {
      if (!this.running) return;
      this.running = false;
      showStatus(`Cannot read the disc: ${err.message}.`);
    } finally {
      this.waitingSince = null;
      this.loading = false;
    }
  }

  // Notes a wait for the disc, if the sound queued doesn't cover it.
  noteWait(ms) {
    if (ms <= AUDIO_TARGET * 1000) return;
    this.waited.count++;
    this.waited.ms += ms;
    this.waited.longest = Math.max(this.waited.longest, ms);
  }

  // Lists the game's discs to put in, when it has several, showing which
  // is in, and lets the player open those that aren't.
  showDiscs() {
    const discs = this.discs ?? [];
    $("discButton").hidden = discs.every(Boolean);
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
    } else {
      this.pendingMedia = n;
    }
    this.showDiscs();
  }

  // The player opened more disc files: keeps the discs they make up.
  async addDiscFiles(files) {
    let opened;
    try {
      opened = Disc.open(this.game, files);
    } catch (err) {
      showStatus(`Cannot open the disc: ${err.message}.`);
      return;
    }
    const added = opened.flatMap((disc, i) => (disc && !this.discs[i] ? [i] : []));
    if (!added.length) {
      showStatus("Those are not the files of a disc that isn't open yet.");
      return;
    }
    for (const i of added) this.discs[i] = opened[i];
    showStatus(`Opened ${added.map((i) => `disc ${i + 1}`).join(", ")}.`);
    this.showDiscs();
    this.discOpened?.();
    this.discOpened = null;
  }

  // Once a second: show progress, store changed saves and ask for misses.
  report(now, speed) {
    // Times the sound ran dry since the last report.
    const dry = this.audio.ring.dry();
    const gaps = dry - (this.dry ?? dry);
    this.dry = dry;
    if (this.waitingSince !== null && now - this.waitingSince > 1000) {
      showStatus("Waiting for the disc: the game carries on once the connection is back.");
    } else if (!this.paused && !this.discOpened) {
      const gapText = gaps > 0 ? ` Sound gaps: ${gaps}.` : "";
      const lost = screen.lost ? " The graphics device was lost: waiting for it to come back." : "";
      const { count, ms, longest } = this.waited;
      const seconds = (ms) => `${(ms / 1000).toFixed(1)} s`;
      const waitText = count ? ` Waits for the disc: ${count}, ${seconds(ms)} in all, the longest ${seconds(longest)}.` : "";
      showStatus(`Running at ${this.frames} fps${speed === 1 ? "" : ` (${speedLabel(speed)})`}.${gapText}${waitText}${lost}`);
    }
    this.showDiscs();
    this.frames = 0;
    this.reportAt = now;
    this.store();
    this.game.post({ type: "misses" });
  }

  // Notes code the module ran through its interpreter (its misses
  // document). Code in ROM only needs its address. Code in RAM needs its
  // bytes too, from the pages of it the module gives, if it gives them.
  noteMisses(doc) {
    this.misses = doc;
    const added = this.issues.noteMisses(doc.locations.filter((l) => !this.handedOver.has(l)));
    const pages = doc.pages?.filter((p) => {
      const ran = this.handedOverPages.get(pageKey(p));
      return !ran || p.ran.some((a) => !ran.has(a));
    }) ?? [];
    this.issues.notePages(pages);
    if (added.length || pages.length) this.showIssues();
  }

  // Empties the list, once the player has its files (or throws it away). The
  // module still reports the misses this session already had: leave those
  // out, so only new ones come back.
  handOver() {
    this.issues.clear();
    this.handedOver = new Set(this.misses?.locations ?? []);
    this.handedOverPages = new Map((this.misses?.pages ?? []).map((p) => [pageKey(p), new Set(p.ran)]));
    this.showIssues();
  }

  // Lists the files for the next build.
  showIssues() {
    const { issues } = this;
    $("issues").hidden = issues.empty;
    const files = [];
    if (issues.misses.size || issues.pages.size) {
      const ram = [...issues.misses].filter((l) => l.startsWith(RAM_SPACE)).length;
      const pages = issues.pages.size ? `, with ${issues.pages.size} pages of RAM code` : "";
      files.push(`${issues.missesName()}.json: ${issues.misses.size} instructions not compiled (${ram} in RAM)${pages}`);
    }
    $("issueFiles").replaceChildren(...files.map((t) => {
      const li = document.createElement("li");
      li.textContent = t;
      return li;
    }));
    issues.persist().then(() => true, () => false).then((stored) => {
      this.stored.issues = stored;
      this.showStorage();
    });
  }

  // Lets go of every key: the page lost focus, so it won't hear them released.
  release() {
    this.turbo = false;
    for (const c of this.players) c.release();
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
}

let session = null;
// The number of games opened: a game still loading when the next is opened
// gives way to it.
let opened = 0;

// Starts a loaded game, the `n`th opened.
async function start(game, media, n) {
  let audio = null;
  try {
    audio = await AudioOut.create(game.info.audio.sample_rate, game.info.audio.channels);
    const level = await screen.ready;
    const [saves, issues] = await Promise.all([new Saves(game.info).stored(), Issues.load(game.info)]);
    if (n === opened) {
      session = new Session(game, audio, media, params.get("gpu") === "0" ? 0 : level, { saves, issues });
      return;
    }
  } catch (err) {
    if (n === opened) showStatus(`Cannot start ${game.info.title}: ${err.message}.`);
  }
  audio?.close();
  game.terminate();
}

// Picks a file from an <input type="file">, clearing it so the same file can
// be picked again.
const picked = (id, handle) => $(id).addEventListener("change", (e) => {
  const file = e.target.files[0];
  e.target.value = "";
  if (file) handle(file);
});

// A module whose game is on a disc waits here until its files are opened.
let waitingForDisc = null;

// Opens the module `name`, whose bytes `load` gives. If its game is on a
// disc, `fetchDiscs` gives its discs, if they are where the module came from,
// as Disc.fetch does.
async function openModule(name, load, fetchDiscs = () => null) {
  if (!screen) return;
  if (session && !(await session.store()) && !confirm("The browser didn't store this game's latest save. Open another game and lose it?")) return;
  const n = ++opened;
  session?.stop();
  session = null;
  $("storage").hidden = true;
  waitingForDisc?.terminate();
  waitingForDisc = null;
  $("discButton").hidden = true;
  $("discPick").hidden = true;
  $("readsDownload").hidden = true;
  showStatus(`Loading ${name}…`);
  let game = null;
  try {
    game = await RemoteGame.load(await load());
    const { media } = game.info;
    const packed = media && n === opened ? fetchDiscs(game) : null;
    if (n !== opened) {
      game.terminate();
      return;
    }
    if (media && !packed) {
      waitingForDisc = game;
      $("discButton").hidden = false;
      const count = mediaDiscs(media).length;
      const which = count > 1 ? `${count} discs: open the first's files (${discFiles(media, 0)}), and the others' if you have them, or the .disc files published with the module`
        : `a disc: open its files (${discFiles(media, 0)}), or the .disc1 file published with the module`;
      showStatus(`${game.info.title} is on ${which}.`);
      return;
    }
    await start(game, packed ?? {}, n);
  } catch (err) {
    game?.terminate();
    if (n === opened) showStatus(`Cannot start ${name}: ${err.message}.`);
  }
}

picked("file", (file) => openModule(file.name, () => file.arrayBuffer()));

// Opens the module at the URL `url`, with its packed discs beside it.
function openUrl(url) {
  const name = decodeURIComponent(url.pathname.split("/").pop());
  const load = async () => {
    const response = await fetch(url);
    if (!response.ok) throw new Error(`its server answered ${response.status}`);
    return response.arrayBuffer();
  };
  openModule(name, load, (game) => Disc.fetch(game, url));
}

// Lists the modules in the folder given to `hoist serve --games`, if one
// was, by the folder in it they are in.
async function listGames() {
  const response = await fetch("games/").catch(() => null);
  if (!response?.ok) return;
  const groups = new Map();
  for (const path of await response.json()) {
    const folder = path.includes("/") ? path.split("/")[0] : "";
    if (!groups.has(folder)) groups.set(folder, document.createElement("optgroup"));
    const group = groups.get(folder);
    group.label = folder;
    group.append(new Option(path.split("/").pop().replace(/\.wasm$/, ""), path));
  }
  $("games").append(...groups.values());
  $("games").hidden = false;
}
$("games").addEventListener("change", (e) => {
  const path = e.target.value;
  // Keys are the game's from here, and the same game can be picked again.
  e.target.value = "";
  e.target.blur();
  if (path) openUrl(new URL(`games/${path.split("/").map(encodeURIComponent).join("/")}`, location));
});
listGames();
// `?game=<address of a module>` opens it at once.
if (params.has("game")) openUrl(new URL(params.get("game"), location));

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
  let discs;
  try {
    discs = Disc.open(game, files);
  } catch (err) {
    showStatus(`Cannot open the disc: ${err.message}.`);
    return;
  }
  // Another game, or this one's files again, was opened meanwhile.
  if (waitingForDisc !== game) return;
  if (!discs[0]) {
    showStatus(`Cannot start without the first disc's files: ${discFiles(game.info.media, 0)}.`);
    return;
  }
  waitingForDisc = null;
  await start(game, { discs }, opened);
});

$("discSelect").addEventListener("change", (e) => session?.changeDisc(+e.target.value));

$("issuesDownload").addEventListener("click", () => {
  if (!session) return;
  // The browser doesn't say whether it was saved, so the list stays.
  session.issues.download();
  showStatus("Downloading. Clear the list once you have the file.");
});
$("readsDownload").addEventListener("click", () => session?.reads.download(session.next));
$("issuesClear").addEventListener("click", () => session?.handOver());

const onSpeed = () => { $("speedValue").textContent = speedLabel(sliderSpeed()); };
$("speed").addEventListener("input", onSpeed);
onSpeed();

window.addEventListener("keydown", (e) => {
  if (e.code === "KeyF" && !e.repeat) $("screen").requestFullscreen?.();
  else session?.key(e, true);
});
window.addEventListener("keyup", (e) => session?.key(e, false));
window.addEventListener("blur", () => session?.release());
// Out of sight, no animation frames come: stop or carry on here.
document.addEventListener("visibilitychange", () => {
  session?.store();
  session?.pump();
});
// Asks before leaving loses a save the browser wouldn't store. What changed
// since the last try is stored as the page closes.
window.addEventListener("beforeunload", (e) => {
  session?.store();
  if (session && !session.stored.saves) e.preventDefault();
});
