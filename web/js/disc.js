// A game's disc: the files of its image, which the module names in
// hoist_info's "media", read a chunk at a time as the game asks, with the
// next chunk read ahead so that streaming (video, music) seldom waits.

// Sectors read at once (about 600 KB), and chunks kept.
const DISC_CHUNK = 256;
const DISC_CHUNKS_KEPT = 8;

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
    this.sectors = Math.floor(start / this.sectorSize);
    // Chunk number to { bytes (once read), promise }, oldest first.
    this.chunks = new Map();
  }

  // The chunk holding sector `lba` as { first, bytes }, if it has been read,
  // or null; reads it if not, and the next chunk either way.
  take(lba) {
    const i = Math.floor(lba / DISC_CHUNK);
    const chunk = this.chunk(i);
    this.chunk(i + 1);
    return chunk?.bytes ? { first: i * DISC_CHUNK, bytes: chunk.bytes } : null;
  }

  // Resolves once the chunk holding sector `lba` is read.
  ready(lba) {
    return this.chunk(Math.floor(lba / DISC_CHUNK))?.promise ?? Promise.resolve();
  }

  chunk(i) {
    const first = i * DISC_CHUNK;
    if (first >= this.sectors) return null;
    let chunk = this.chunks.get(i);
    if (chunk) {
      this.chunks.delete(i); // Most recently used goes last.
    } else {
      chunk = { bytes: null };
      chunk.promise = this.read(first, DISC_CHUNK).then((bytes) => { chunk.bytes = bytes; });
      // A failed read is retried next time it is wanted.
      chunk.promise.catch(() => this.chunks.delete(i));
    }
    this.chunks.set(i, chunk);
    while (this.chunks.size > DISC_CHUNKS_KEPT) this.chunks.delete(this.chunks.keys().next().value);
    return chunk;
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
