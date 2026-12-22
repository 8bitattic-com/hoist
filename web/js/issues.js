// What the next build should learn from, per game, kept in local storage
// until it is downloaded into recordings/<console>/<library id>/: the
// misses, every instruction a module ran through its interpreter because
// the build did not compile it. The build adds them to the game's labels.
// Modules that can (the PlayStation's and the Nintendo 64's) also give the
// pages of RAM that code ran from, so the build compiles it. Each download
// is its own file: its pages are the only copy of that code.

// Downloads `doc` as `<name>.json`.
const downloadJson = (doc, name) => {
  const a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob([JSON.stringify(doc)], { type: "application/json" }));
  a.download = `${name}.json`;
  a.click();
};

// A file name made from a game's title.
const slug = (title) => title.replace(/[^\w.-]+/g, "_");

// The time now, for naming files: 20261220T210931.
const fileStamp = () => new Date().toISOString().replace(/[-:]/g, "").slice(0, 15);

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
    this.pages = new Map();
    this.notePages(stored?.pages ?? []);
    // When the first miss in the list was noted, which names the file.
    this.stamp = stored?.stamp ?? null;
  }

  get empty() { return this.misses.size === 0 && this.pages.size === 0; }

  missesName() {
    this.stamp ??= fileStamp();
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

  // Throws if local storage is full.
  persist() {
    const data = { misses: [...this.misses], pages: this.pageList(), stamp: this.stamp };
    localStorage.setItem(this.key, JSON.stringify(data));
  }

  download() {
    const { info } = this;
    if (this.empty) return;
    const doc = {
      format: MISSES_FORMAT, console: info.console, title: info.title,
      locations: [...this.misses].sort(),
    };
    if (this.pages.size) doc.pages = this.pageList();
    downloadJson(doc, this.missesName());
  }

  pageList() {
    return [...this.pages.values()].map((p) => ({ addr: p.addr, bytes: p.bytes, ran: [...p.ran].sort() }));
  }

  clear() {
    this.misses.clear();
    this.pages.clear();
    this.stamp = null;
    localStorage.removeItem(this.key);
  }
}
