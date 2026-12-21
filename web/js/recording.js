// Input recordings: the button mask at each frame where it changes, each
// axis value where it changes, and each change of disc, from power-on, plus
// the save the game started with. `hoist build` replays every recording in
// recordings/<console>/<library id>/.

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

class Recording {
  constructor(info, save, frames = 0, inputs = [], last = -1, axes = [], lastAxes = [], media = []) {
    this.info = info;
    this.save = save;
    this.frames = frames;
    this.inputs = inputs;
    this.last = last;
    // Axis changes as [frame, axis, value]; every axis starts at 0.
    this.axes = axes;
    this.lastAxes = lastAxes.slice();
    // Disc changes as [frame, disc], before the frame: -1 opens the lid.
    // Play starts with the first disc in.
    this.media = media;
    // Named by when it started, so each play session has its own file.
    this.name = `${slug(info.title)}-${fileStamp()}`;
    // What went wrong during it: { frame, kind, detail }.
    this.issues = [];
  }

  // Carries on recording after a replay finishes.
  static after(replay) {
    const { doc } = replay;
    return new Recording(replay.info, doc.save, doc.frames, doc.inputs.slice(), replay.held,
      (doc.axes ?? []).slice(), replay.axesHeld, (doc.media ?? []).slice());
  }

  // A replay that is still running, cut where it has got to.
  static upTo(replay) {
    const { doc } = replay;
    const inputs = doc.inputs.filter(([f]) => f < replay.frame);
    const axes = (doc.axes ?? []).filter(([f]) => f < replay.frame);
    const media = (doc.media ?? []).filter(([f]) => f < replay.frame);
    return new Recording(replay.info, doc.save, replay.frame, inputs, replay.held, axes, replay.axesHeld, media);
  }

  push({ buttons, axes, media }) {
    if (media !== undefined) this.media.push([this.frames, media]);
    if (buttons !== this.last) {
      this.inputs.push([this.frames, buttons]);
      this.last = buttons;
    }
    axes.forEach((v, i) => {
      if (v !== (this.lastAxes[i] ?? 0)) {
        this.axes.push([this.frames, i, v]);
        this.lastAxes[i] = v;
      }
    });
    this.frames++;
  }

  // The file `hoist build` reads, as of now: copies, so play carrying on
  // after a problem doesn't add inputs past the frames the file says it has.
  doc() {
    const { info } = this;
    return {
      format: RECORDING_FORMAT, console: info.console, title: info.title, frames: this.frames,
      save: this.save, inputs: this.inputs.slice(), axes: this.axes.slice(), media: this.media.slice(),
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
    this.frame = 0;
    this.next = 0;
    this.held = 0;
    this.nextAxis = 0;
    this.axesHeld = (info.ports[0]?.axes ?? []).map(() => 0);
    this.nextMedia = 0;
  }

  get done() { return this.frame >= this.doc.frames; }

  // The input for the next frame: the button mask, the axis values, and
  // the disc to change to, if any.
  input() {
    const { inputs } = this.doc;
    const axes = this.doc.axes ?? [];
    const media = this.doc.media ?? [];
    while (this.next < inputs.length && inputs[this.next][0] <= this.frame) this.held = inputs[this.next++][1];
    while (this.nextAxis < axes.length && axes[this.nextAxis][0] <= this.frame) {
      const [, i, v] = axes[this.nextAxis++];
      if (i < this.axesHeld.length) this.axesHeld[i] = v;
    }
    let disc;
    while (this.nextMedia < media.length && media[this.nextMedia][0] <= this.frame) disc = media[this.nextMedia++][1];
    this.frame++;
    return { buttons: this.held, axes: this.axesHeld.slice(), media: disc };
  }
}
