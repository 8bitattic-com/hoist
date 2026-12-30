// A game's discs, read a chunk at a time as the game asks, with the next
// chunks read ahead so that streaming (video, music) seldom waits. They are
// opened from the files of each disc's image, which the module names in
// hoist_info's "media", or from the game packed by `hoist pack`: its files,
// or their address.

// Sectors read ahead and kept (a sector is about 2 KB), and to a chunk of
// an image's files. Kept are the last read, and those loaded by the disc map.
const DISC_AHEAD = 256;
const DISC_KEPT = 8192;
const DISC_CHUNK = 64;

// The files of each of a module's discs: "media.discs", or "media.files"
// from modules made before games could have several discs.
const mediaDiscs = (media) => (media.discs ?? [{ files: media.files }]).map((d) => d.files);

class Disc {
  // Each of the discs of the module `info` is from whose files are all
  // among `files` (the File objects the player opened); null for the
  // others. Throws if a packed game is another one.
  static async open(info, files) {
    const byName = new Map([...files].map((f) => [f.name, f]));
    const there = ({ name, size }) => byName.get(name)?.size === size;
    const discs = mediaDiscs(info.media).map((wanted) =>
      wanted.every(there) ? Disc.image(info.media.sector_size, wanted.map(({ name }) => byName.get(name))) : null);
    for (const file of files) {
      if (!file.name.endsWith(".index")) continue;
      const index = Disc.index(info, file.name, await file.arrayBuffer());
      index.discs.forEach((disc, n) => {
        // A disc can have chunks in another's file.
        const wanted = new Set(disc.chunks.map((c) => c.file));
        if ([...wanted].every((f) => there(index.files[f]))) {
          discs[n] ??= Disc.packed(disc, index.files.map(({ name }) => byName.get(name)));
        }
      });
    }
    return discs;
  }

  // All the discs of the module `info` is from, packed, whose index is at
  // the URL `url` with the data files beside it, and what loads them ahead
  // if there is a disc map: { discs, ahead }. Null if there is no index.
  static async fetch(info, url) {
    const mapUrl = new URL(url);
    mapUrl.pathname = mapUrl.pathname.replace(/\.index$/, ".discmap");
    const [response, map] = await Promise.all([fetch(url), DiscMap.fetch(mapUrl, info.sha1)]);
    if (response.status === 404) return null;
    if (!response.ok) throw new Error(`its server answered ${response.status}`);
    const index = Disc.index(info, "the index", await response.arrayBuffer());
    // One for all the discs, so that a change of disc gives up the last's.
    const files = new RemoteFiles(index.files.map(({ name }) => new URL(encodeURIComponent(name), url)));
    const discs = index.discs.map(({ sector_size, chunks }) => {
      const read = async (chunk) => unpackChunk(new Blob([await files.read(chunk)]), chunk, sector_size);
      return new Disc(sector_size, chunks, read, (wanted) => files.only(wanted));
    });
    return { discs, ahead: map && new LoadAhead(map, discs, files) };
  }

  // The index in `buffer`, which must be of the game `info` is from.
  static index(info, name, buffer) {
    const index = readPackedIndex(buffer);
    if (index.sha1 !== info.sha1) throw new Error(`${name} is another game's, or another version's`);
    return index;
  }

  // A disc whose image is `files`, end to end.
  static image(sectorSize, files) {
    const parts = [];
    let end = 0;
    for (const file of files) {
      parts.push({ file, start: end });
      end += file.size;
    }
    const sectors = Math.floor(end / sectorSize);
    const chunks = Array.from({ length: Math.ceil(sectors / DISC_CHUNK) }, (_, i) =>
      ({ first: i * DISC_CHUNK, count: Math.min(DISC_CHUNK, sectors - i * DISC_CHUNK) }));
    return new Disc(sectorSize, chunks, async ({ first, count }) => {
      const begin = first * sectorSize, stop = begin + count * sectorSize;
      const slices = parts.filter(({ file, start }) => start < stop && start + file.size > begin)
        .map(({ file, start }) => file.slice(Math.max(0, begin - start), stop - start));
      return new Uint8Array(await new Blob(slices).arrayBuffer());
    });
  }

  // A disc of a packed game, whose data files are `files`.
  static packed({ sector_size, chunks }, files) {
    return new Disc(sector_size, chunks, (chunk) =>
      unpackChunk(files[chunk.file].slice(chunk.offset, chunk.offset + chunk.length), chunk, sector_size));
  }

  // `chunks` are the disc's, in order, each with the number of its `first`
  // sector and the `count` it has; `read` gives a chunk's sectors. `only`
  // gives up reading all chunks but some, whose reads then fail.
  constructor(sectorSize, chunks, read, only = () => {}) {
    this.sectorSize = sectorSize;
    this.chunks = chunks;
    this.read = read;
    this.only = only;
    // Chunks read or being read, by number, as { bytes (once read),
    // promise }, oldest first, and how many sectors they have.
    this.kept = new Map();
    this.sectorsKept = 0;
  }

  // The number of the chunk that has sector `lba`.
  chunkOf(lba) {
    let low = 0, high = this.chunks.length - 1;
    while (low < high) {
      const middle = (low + high + 1) >> 1;
      if (this.chunks[middle].first <= lba) low = middle;
      else high = middle - 1;
    }
    return low;
  }

  // Up to `count` sectors from `lba`, as many as are in its chunk, if that
  // has been read, or null; reads it if not, and the next chunks either way.
  take(lba, count) {
    const bytes = this.want(lba);
    const at = (lba - this.chunks[this.chunkOf(lba)].first) * this.sectorSize;
    return bytes?.slice(at, at + count * this.sectorSize) ?? null;
  }

  // Reads the chunk with sector `lba`, and the next ones, unless they are
  // read already. Returns the first's sectors, or null until they are.
  want(lba) {
    const i = this.chunkOf(lba);
    const { bytes } = this.chunk(i);
    let end = i + 1;
    while (end < this.chunks.length && this.chunks[end].first <= lba + DISC_AHEAD) end++;
    // Nothing the game wanted before should hold this up.
    if (!bytes) this.only(this.chunks.slice(i, end));
    for (let n = i + 1; n < end; n++) this.chunk(n);
    return bytes;
  }

  // Reads the chunks with the `count` sectors from `lba` that aren't read
  // yet, for later; returns how many.
  load(lba, count) {
    let asked = 0;
    for (let i = this.chunkOf(lba); i < this.chunks.length && this.chunks[i].first < lba + count; i++) {
      if (this.kept.has(i)) continue;
      this.chunk(i);
      asked++;
    }
    return asked;
  }

  // Resolves once the chunk with sector `lba` is read.
  ready(lba) {
    return this.chunk(this.chunkOf(lba)).promise;
  }

  chunk(i) {
    let chunk = this.kept.get(i);
    if (chunk) {
      this.kept.delete(i); // Most recently used goes last.
    } else {
      chunk = { bytes: null };
      chunk.promise = this.read(this.chunks[i]).then((bytes) => { chunk.bytes = bytes; });
      // A failed read is retried next time it is wanted.
      chunk.promise.catch(() => this.drop(i, chunk));
      this.sectorsKept += this.chunks[i].count;
    }
    this.kept.set(i, chunk);
    // A few always, however large: the one asked for and those after it.
    while (this.sectorsKept > DISC_KEPT && this.kept.size > 4) this.drop(this.kept.keys().next().value);
    return chunk;
  }

  // Lets go of chunk `i`, if it is still `chunk` (or whatever it is).
  drop(i, chunk = this.kept.get(i)) {
    if (this.kept.get(i) !== chunk) return;
    this.kept.delete(i);
    this.sectorsKept -= this.chunks[i].count;
  }
}
