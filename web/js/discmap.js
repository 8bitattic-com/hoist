// Loading a disc ahead of the game, by its disc map: what play so far read
// after each part of the discs. `hoist build` puts it in the module, and the
// documentation describes it in reference/disc-format.md. It is only hints.

// Blocks looked ahead for from the start, for the intro, and later.
const AHEAD_FIRST = 64;
const AHEAD = 24;
// Blocks of each part jumped to: once the game is there, reading ahead in
// order gets the rest.
const AHEAD_HEAD = 4;
// Chunks to a request: few, so that one no longer wanted costs little.
const AHEAD_CHUNKS = 4;

class DiscMap {
  // The map in `buffer`, or null if there is none to use.
  static read(buffer) {
    if (!buffer) return null;
    const map = JSON.parse(new TextDecoder().decode(buffer));
    if (map.format === "hoist-discmap-2") return new DiscMap(map);
    console.warn(`playing without the disc map: its format is ${map.format}`);
    return null;
  }

  constructor({ block, first, next }) {
    this.block = block;
    // What followed each block, by its key, as [disc, block]: the next one
    // on the disc before others.
    this.first = first;
    this.next = new Map(next.map(([disc, b, after]) => {
      const on = ([d, to]) => d === disc && to === b + 1;
      return [DiscMap.key(disc, b), [...after.filter(on), ...after.filter((a) => !on(a))]];
    }));
  }

  static key(disc, block) { return disc * 2 ** 32 + block; }

  // Up to `most` blocks the game may read from sector `lba` of `disc` (or,
  // without, from power-on), as [disc, first sector], the soonest first.
  ahead(most, disc = -1, lba = 0) {
    const out = [];
    const seen = new Set();
    // Blocks to look at, in turn: `run` is how many blocks they are after
    // the last jump.
    const queue = [];
    const add = (d, block, run) => {
      const key = DiscMap.key(d, block);
      if (seen.has(key)) return;
      seen.add(key);
      queue.push({ disc: d, block, run });
    };
    if (disc < 0) for (const [d, b] of this.first) add(d, b, 0);
    else add(disc, Math.floor(lba / this.block), 0);
    for (let i = 0; i < queue.length && out.length < most; i++) {
      const { disc: from, block, run } = queue[i];
      if (run < AHEAD_HEAD) out.push([from, block * this.block]);
      for (const [d, b] of this.next.get(DiscMap.key(from, block)) ?? []) {
        add(d, b, d === from && b === block + 1 ? run + 1 : 0);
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
