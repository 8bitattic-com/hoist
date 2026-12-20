// A game's disc: the files of its image, which the module names in
// hoist_info's "media", read a few sectors at a time as the game asks.

class Disc {
  // `files` are the File objects the player opened; throws unless every
  // file the module names is there, at its size.
  constructor(media, files) {
    const byName = new Map([...files].map((f) => [f.name, f]));
    this.sectorSize = media.sector_size;
    this.parts = [];
    let start = 0;
    const missing = [];
    for (const { name, size } of media.files) {
      const file = byName.get(name);
      if (!file || file.size !== size) missing.push(name);
      this.parts.push({ file, start, size });
      start += size;
    }
    if (missing.length) throw new Error(`open the disc's files: ${missing.join(", ")}`);
  }

  // Whole sectors from `first`, as many of `count` as the disc has.
  async read(first, count) {
    const begin = first * this.sectorSize;
    const end = begin + count * this.sectorSize;
    const out = new Uint8Array(end - begin);
    let filled = 0;
    for (const { file, start, size } of this.parts) {
      const a = Math.max(begin, start), b = Math.min(end, start + size);
      if (a >= b) continue;
      const bytes = new Uint8Array(await file.slice(a - start, b - start).arrayBuffer());
      out.set(bytes, a - begin);
      filled = Math.max(filled, b - begin);
    }
    return out.subarray(0, filled - (filled % this.sectorSize));
  }
}
