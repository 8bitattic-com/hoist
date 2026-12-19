// What the next build should learn from, per game, kept in local storage
// until it is downloaded into recordings/<library id>/:
//
// - the misses: every instruction a module ran through its interpreter
//   because the build did not compile it. The build adds them to the
//   game's labels.
// - a recording of each play session that met something only a replay can
//   show (an error, or code in RAM that was not compiled), from power-on to
//   the problem.

const MISSES_FORMAT = "hoist-misses-1";
// Module misses in RAM have this space (labels format `space:address`).
const RAM_SPACE = "ffff:";

class Issues {
  constructor(info) {
    this.info = info;
    this.key = `hoist-issues:${info.console}:${info.title}`;
    let stored = null;
    try {
      stored = JSON.parse(localStorage.getItem(this.key));
    } catch { /* start afresh */ }
    this.misses = new Set(stored?.misses ?? []);
    // { name, doc } for each recording file.
    this.recordings = stored?.recordings ?? [];
  }

  get empty() { return this.misses.size === 0 && this.recordings.length === 0; }

  missesName() { return `${slug(this.info.title)}-misses`; }

  // Adds a module's misses; returns the ones that are new.
  noteMisses(locations) {
    const added = locations.filter((l) => !this.misses.has(l));
    for (const l of added) this.misses.add(l);
    return added;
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
    const data = { misses: [...this.misses], recordings: this.recordings };
    localStorage.setItem(this.key, JSON.stringify(data));
  }

  download() {
    const { info } = this;
    if (this.misses.size) {
      downloadJson({
        format: MISSES_FORMAT, console: info.console, title: info.title,
        locations: [...this.misses].sort(),
      }, this.missesName());
    }
    for (const { name, doc } of this.recordings) downloadJson(doc, name);
  }

  clear() {
    this.misses.clear();
    this.recordings = [];
    localStorage.removeItem(this.key);
  }
}
