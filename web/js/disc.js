// A game's discs: the files of each disc's image, which the module names
// in hoist_info's "media", read a chunk at a time as the game asks, with
// the next chunk read ahead so that streaming (video, music) seldom waits.

// Sectors read at once (about 600 KB), and chunks kept.
const DISC_CHUNK = 256;
const DISC_CHUNKS_KEPT = 8;

// The files of each of a module's discs: "media.discs", or "media.files"
// from modules made before games could have several discs.
const mediaDiscs = (media) => (media.discs ?? [{ files: media.files }]).map((d) => d.files);

class Disc {
  // Each of the module's discs whose files are all among `files` (the File
  // objects the player opened), at their sizes; null for the others.
  static open(media, files) {
    const byName = new Map([...files].map((f) => [f.name, f]));
    return mediaDiscs(media).map((wanted) =>
      wanted.every(({ name, size }) => byName.get(name)?.size === size)
        ? new Disc(media.sector_size, wanted.map(({ name }) => byName.get(name)))
        : null);
  }

  // `files` are the disc's files, in order.
  constructor(sectorSize, files) {
    this.sectorSize = sectorSize;
    this.parts = [];
    let start = 0;
    for (const file of files) {
      this.parts.push({ file, start, size: file.size });
      start += file.size;
    }
    this.sectors = Math.floor(start / this.sectorSize);
    // Chunk number to { bytes (once read), promise }, oldest first.
    this.chunks = new Map();
  }

  // Up to `count` sectors from `lba`, as many as are in its chunk, if that
  // has been read, or null; reads it if not, and the next chunk either way.
  take(lba, count) {
    const i = Math.floor(lba / DISC_CHUNK);
    const chunk = this.chunk(i);
    this.chunk(i + 1);
    const at = (lba - i * DISC_CHUNK) * this.sectorSize;
    return chunk?.bytes?.slice(at, at + count * this.sectorSize) ?? null;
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
