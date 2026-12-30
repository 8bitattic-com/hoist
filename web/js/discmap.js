// Loading a disc ahead of the game, by its disc map: what play so far read
// after each part of the discs (`hoist map` makes it, and the documentation
// describes it in reference/disc-format.md). It is only hints.

// Blocks looked ahead for from the start, for the intro, and later.
const AHEAD_FIRST = 64;
const AHEAD = 24;
// Blocks of each part jumped to: once the game is there, reading ahead in
// order gets the rest.
const AHEAD_HEAD = 4;
// What each jump takes off a guess, so that the soonest go first; and the
// least likely guess to load.
const AHEAD_JUMP = 0.9;
const AHEAD_LEAST = 0.03;
// Chunks to a request: few, so that one no longer wanted costs little.
const AHEAD_CHUNKS = 4;

class DiscMap {
  // The map at `url` for the game `sha1`, or null if there is none to use.
  static async fetch(url, sha1) {
    try {
      const response = await fetch(url);
      if (!response.ok) return null;
      const map = await response.json();
      if (map.format !== "hoist-discmap-1" || map.sha1 !== sha1) throw new Error("it isn't this game's");
      return new DiscMap(map);
    } catch (err) {
      console.warn(`playing without the disc map: ${err.message}`);
      return null;
    }
  }

  constructor({ block, first, next }) {
    this.block = block;
    // By a block's key, what followed it: [disc, block, share of times].
    const shares = (after) => {
      const all = after.reduce((n, [, , times]) => n + times, 0);
      return after.map(([disc, b, times]) => [disc, b, times / all]);
    };
    this.first = shares(first);
    this.next = new Map(next.map(([disc, b, after]) => [DiscMap.key(disc, b), shares(after)]));
  }

  static key(disc, block) { return disc * 2 ** 32 + block; }

  // Up to `most` blocks the game is likely to read from sector `lba` of
  // `disc` (or, without, from power-on), as [disc, first sector], the
  // likeliest and soonest first.
  ahead(most, disc = -1, lba = 0) {
    const out = [];
    const seen = new Set();
    // Blocks to look at, by likelihood: `run` is how many blocks they are
    // after the last jump.
    const queue = [];
    const add = (disc, block, likely, run) => {
      if (likely < AHEAD_LEAST || seen.has(DiscMap.key(disc, block))) return;
      let at = queue.length;
      while (at > 0 && queue[at - 1].likely < likely) at--;
      queue.splice(at, 0, { disc, block, likely, run });
    };
    if (disc < 0) for (const [d, b, share] of this.first) add(d, b, share, 0);
    else add(disc, Math.floor(lba / this.block), 1, 0);
    while (queue.length && out.length < most) {
      const { disc, block, likely, run } = queue.shift();
      const key = DiscMap.key(disc, block);
      if (seen.has(key)) continue;
      seen.add(key);
      if (run < AHEAD_HEAD) out.push([disc, block * this.block]);
      for (const [d, b, share] of this.next.get(key) ?? []) {
        if (d === disc && b === block + 1) add(d, b, likely * share, run + 1);
        else add(d, b, likely * share * AHEAD_JUMP, 0);
      }
    }
    return out;
  }
}

// Loads what the map says is next while nothing the game asked for is
// loading.
class LoadAhead {
  // `discs` all read `files` (RemoteFiles).
  constructor(map, discs, files) {
    this.map = map;
    this.discs = discs;
    this.files = files;
    this.queue = [];
  }

  // The game starts: loads its intro.
  start() {
    this.files.onidle = () => this.load();
    this.queue = this.map.ahead(AHEAD_FIRST);
    this.load();
  }

  stop() {
    this.files.onidle = null;
    this.queue = [];
  }

  // The game reads, or is about to, from sector `lba` of `disc`.
  at(disc, lba) {
    this.queue = this.map.ahead(AHEAD, disc, lba);
    this.load();
  }

  load() {
    if (!this.files.idle) return;
    for (let asked = 0; this.queue.length && asked < AHEAD_CHUNKS;) {
      const [disc, lba] = this.queue.shift();
      asked += this.discs[disc]?.load(lba, this.map.block) ?? 0;
    }
  }
}
