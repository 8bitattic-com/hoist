// Input recordings: the button mask at each frame where it changes, from
// power-on, plus the save the game started with. `hoist build` replays every
// recording in recordings/<library id>/.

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

class Recording {
  constructor(info, save, frames = 0, inputs = [], last = -1) {
    this.info = info;
    this.save = save;
    this.frames = frames;
    this.inputs = inputs;
    this.last = last;
    // Named by when it started, so each play session has its own file.
    const stamp = new Date().toISOString().replace(/[-:]/g, "").slice(0, 15);
    this.name = `${slug(info.title)}-${stamp}`;
    // What went wrong during it: { frame, kind, detail }.
    this.issues = [];
  }

  // Carries on recording after a replay finishes.
  static after(replay) {
    const { doc } = replay;
    return new Recording(replay.info, doc.save, doc.frames, doc.inputs.slice(), replay.held);
  }

  // A replay that is still running, cut where it has got to.
  static upTo(replay) {
    const { doc } = replay;
    const inputs = doc.inputs.filter(([f]) => f < replay.frame);
    return new Recording(replay.info, doc.save, replay.frame, inputs, replay.held);
  }

  push(mask) {
    if (mask !== this.last) {
      this.inputs.push([this.frames, mask]);
      this.last = mask;
    }
    this.frames++;
  }

  // The file `hoist build` reads.
  doc() {
    const { info } = this;
    return {
      format: RECORDING_FORMAT, console: info.console, title: info.title,
      frames: this.frames, save: this.save, inputs: this.inputs, issues: this.issues,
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
    this.frame = 0;
    this.next = 0;
    this.held = 0;
  }

  get done() { return this.frame >= this.doc.frames; }

  // The button mask for the next frame.
  mask() {
    const { inputs } = this.doc;
    while (this.next < inputs.length && inputs[this.next][0] <= this.frame) this.held = inputs[this.next++][1];
    this.frame++;
    return this.held;
  }
}
