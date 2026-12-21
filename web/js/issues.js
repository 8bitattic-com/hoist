// What the next build should learn from, per game, kept in local storage
// until it is downloaded into recordings/<library id>/:
//
// - the misses: every instruction a module ran through its interpreter
//   because the build did not compile it. The build adds them to the
//   game's labels. Modules that can (the PlayStation's) also give the pages
//   of RAM that code ran from, so the build compiles it without a replay.
//   Each download is its own file, kept like a recording: its pages are
//   the only copy of that code.
// - a recording of each play session that met something only a replay can
//   show (an error, or code in RAM that was not compiled and has no page),
//   from power-on to the problem.

const MISSES_FORMAT = "hoist-misses-1";
// Module misses in RAM have this space (labels format `space:address`).
const RAM_SPACE = "ffff:";

// A page of RAM code is the same page if it is at the same place with the same bytes.
const pageKey = (p) => `${p.addr}:${p.bytes}`;

class Issues {
  constructor(info) {
    this.info = info;
    this.key = `hoist-issues:${info.console}:${info.title}`;
    let stored = null;
    try {
      stored = JSON.parse(localStorage.getItem(this.key));
    } catch { /* start afresh */ }
    this.misses = new Set(stored?.misses ?? []);
    // Pages of RAM code, by pageKey: { addr, bytes, ran: Set }.
    this.pages = new Map((stored?.pages ?? []).map((p) => [pageKey(p), { ...p, ran: new Set(p.ran) }]));
    // When the first miss in the list was noted, which names the file.
    this.stamp = stored?.stamp ?? null;
    // { name, doc } for each recording file.
    this.recordings = stored?.recordings ?? [];
  }

  get empty() { return this.misses.size === 0 && this.pages.size === 0 && this.recordings.length === 0; }

  missesName() {
    this.stamp ??= new Date().toISOString().replace(/[-:]/g, "").slice(0, 15);
    return `${slug(this.info.title)}-misses-${this.stamp}`;
  }

  // Adds a module's misses; returns the ones that are new.
  noteMisses(locations) {
    const added = locations.filter((l) => !this.misses.has(l));
    for (const l of added) this.misses.add(l);
    return added;
  }

  // Adds a module's pages of RAM code, and what ran from them.
  notePages(pages) {
    for (const p of pages) {
      const key = pageKey(p);
      const kept = this.pages.get(key);
      if (kept) for (const a of p.ran) kept.ran.add(a);
      else this.pages.set(key, { addr: p.addr, bytes: p.bytes, ran: new Set(p.ran) });
    }
  }

  // Keeps (or updates) a session's recording.
  keep(recording) {
    const entry = { name: recording.name, doc: recording.doc() };
    const i = this.recordings.findIndex((r) => r.name === entry.name);
    if (i < 0) this.recordings.push(entry);
    else this.recordings[i] = entry;
  }

  // Every error, with the recording that leads up to it.
  errors() {
    return this.recordings.flatMap(({ name, doc }) =>
      doc.issues.filter((x) => x.kind === "error").map((x) => ({ name, ...x })));
  }

  // Throws if local storage is full.
  persist() {
    const data = {
      misses: [...this.misses], pages: this.pageList(), stamp: this.stamp, recordings: this.recordings,
    };
    localStorage.setItem(this.key, JSON.stringify(data));
  }

  download() {
    const { info } = this;
    if (this.misses.size || this.pages.size) {
      const doc = {
        format: MISSES_FORMAT, console: info.console, title: info.title,
        locations: [...this.misses].sort(),
      };
      if (this.pages.size) doc.pages = this.pageList();
      downloadJson(doc, this.missesName());
    }
    for (const { name, doc } of this.recordings) downloadJson(doc, name);
  }

  pageList() {
    return [...this.pages.values()].map((p) => ({ addr: p.addr, bytes: p.bytes, ran: [...p.ran].sort() }));
  }

  clear() {
    this.misses.clear();
    this.pages.clear();
    this.stamp = null;
    this.recordings = [];
    localStorage.removeItem(this.key);
  }
}
