// Input recordings: each port's button mask at each frame where it
// changes, each axis value where it changes, and each change of disc, from
// power-on, plus the saves the game started with. `hoist build` replays
// every recording in recordings/<console>/<library id>/.

const RECORDING_FORMAT = "hoist-inputs-1";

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

// A change's port: left out for port 0.
const port = (entry, at) => entry[at] ?? 0;

// Each port's held buttons and axis values, all 0.
const nothingHeld = (info) => ({
  buttons: info.ports.map(() => 0),
  axes: info.ports.map((p) => (p.axes ?? []).map(() => 0)),
});

class Recording {
  // `saves` are each slot's save at the start (base64, or null).
  constructor(info, saves, frames = 0, inputs = [], axes = [], media = [], held = nothingHeld(info), plugs = []) {
    this.info = info;
    this.saves = saves;
    this.frames = frames;
    // Button changes as [frame, mask], or [frame, mask, port] for port 1 on.
    this.inputs = inputs;
    // Axis changes as [frame, axis, value] (with a port after for port 1
    // on); every axis starts at 0.
    this.axes = axes;
    // Disc changes as [frame, disc], before the frame: -1 opens the lid.
    // Play starts with the first disc in.
    this.media = media;
    // Controllers plugged in (1) or out (0) as [frame, port, 1 or 0],
    // before the frame. Every port starts with one in.
    this.plugs = plugs;
    this.held = { buttons: held.buttons.slice(), axes: held.axes.map((a) => a.slice()) };
    // Named by when it started, so each play session has its own file.
    this.name = `${slug(info.title)}-${fileStamp()}`;
    // What went wrong during it: { frame, kind, detail }.
    this.issues = [];
  }

  // Carries on recording after a replay finishes.
  static after(replay) {
    const { doc } = replay;
    return new Recording(replay.info, replay.saves, doc.frames, doc.inputs.slice(),
      (doc.axes ?? []).slice(), (doc.media ?? []).slice(), replay.held, (doc.plugs ?? []).slice());
  }

  // A replay that is still running, cut where it has got to.
  static upTo(replay) {
    const { doc } = replay;
    const before = ([f]) => f < replay.frame;
    return new Recording(replay.info, replay.saves, replay.frame, doc.inputs.filter(before),
      (doc.axes ?? []).filter(before), (doc.media ?? []).filter(before), replay.held,
      (doc.plugs ?? []).filter(before));
  }

  push({ buttons, axes, media, plugs }) {
    const f = this.frames;
    for (const [p, on] of plugs ?? []) this.plugs.push([f, p, on]);
    if (media !== undefined) this.media.push([f, media]);
    buttons.forEach((mask, p) => {
      if (mask === this.held.buttons[p]) return;
      this.inputs.push(p ? [f, mask, p] : [f, mask]);
      this.held.buttons[p] = mask;
    });
    axes.forEach((values, p) => values.forEach((v, i) => {
      if (v === (this.held.axes[p][i] ?? 0)) return;
      this.axes.push(p ? [f, i, v, p] : [f, i, v]);
      this.held.axes[p][i] = v;
    }));
    this.frames++;
  }

  // The file `hoist build` reads, as of now: copies, so play carrying on
  // after a problem doesn't add inputs past the frames the file says it has.
  doc() {
    const { info } = this;
    return {
      format: RECORDING_FORMAT, console: info.console, title: info.title, frames: this.frames,
      save: this.saves[0] ?? null, saves: this.saves, inputs: this.inputs.slice(), axes: this.axes.slice(),
      media: this.media.slice(), plugs: this.plugs.slice(),
      issues: this.issues.slice(),
    };
  }
}

class Replay {
  // Throws if the text is not a recording for this module's console.
  constructor(info, text) {
    let doc;
    try {
      doc = JSON.parse(text);
    } catch {
      throw new Error("not a recording");
    }
    if (doc.format !== RECORDING_FORMAT || doc.console !== info.console) {
      throw new Error("not a recording for this console");
    }
    this.info = info;
    this.doc = doc;
    // Each slot's save at the start: older recordings have only slot 0's.
    this.saves = doc.saves ?? [doc.save ?? null];
    this.frame = 0;
    this.next = 0;
    this.nextAxis = 0;
    this.nextMedia = 0;
    this.nextPlug = 0;
    this.held = nothingHeld(info);
  }

  get done() { return this.frame >= this.doc.frames; }

  // The input for the next frame: each port's button mask and axis
  // values, and the disc to change to, if any.
  input() {
    const { inputs } = this.doc;
    const axes = this.doc.axes ?? [];
    const media = this.doc.media ?? [];
    const { held } = this;
    while (this.next < inputs.length && inputs[this.next][0] <= this.frame) {
      const e = inputs[this.next++];
      if (port(e, 2) < held.buttons.length) held.buttons[port(e, 2)] = e[1];
    }
    while (this.nextAxis < axes.length && axes[this.nextAxis][0] <= this.frame) {
      const e = axes[this.nextAxis++];
      const values = held.axes[port(e, 3)];
      if (values && e[1] < values.length) values[e[1]] = e[2];
    }
    let disc;
    while (this.nextMedia < media.length && media[this.nextMedia][0] <= this.frame) disc = media[this.nextMedia++][1];
    const allPlugs = this.doc.plugs ?? [];
    const plugs = [];
    while (this.nextPlug < allPlugs.length && allPlugs[this.nextPlug][0] <= this.frame) {
      const [, p, on] = allPlugs[this.nextPlug++];
      plugs.push([p, on]);
    }
    this.frame++;
    return { buttons: held.buttons.slice(), axes: held.axes.map((a) => a.slice()), media: disc, plugs };
  }
}
