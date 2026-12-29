// What a session reads of its discs, to learn how games load: which sectors,
// in what order and when. The module only asks for sectors it hasn't got,
// so reading again what it read lately isn't seen.

const READS_FORMAT = "hoist-reads-1";

class Reads {
  constructor(info) {
    this.info = info;
    // Runs of sectors, in the order asked for: [frame, disc, first, count].
    this.runs = [];
  }

  // The game asked for `count` sectors from `first`, during `frame`.
  note(frame, disc, first, count) {
    const last = this.runs.at(-1);
    if (last && last[1] === disc && last[2] + last[3] === first) last[3] += count;
    else this.runs.push([frame, disc, first, count]);
  }

  // `frames` have run so far.
  download(frames) {
    const { console, title, sha1, video, media } = this.info;
    const sectors = mediaDiscs(media).map((files) => files.reduce((n, f) => n + f.size, 0) / media.sector_size);
    const doc = { format: READS_FORMAT, console, title, sha1, fps: video.fps, frames, sectors, runs: this.runs };
    downloadJson(doc, `${slug(title)}-reads-${fileStamp()}`);
  }
}
