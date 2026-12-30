// Discs in hoist's own format, as `hoist build` packs them: an index, in the
// module, and a data file for each disc with its sectors in chunks compressed
// one by one.
// The format is described in the documentation (reference/disc-format.md).

const PACKED_MAGIC = "hoist-disc-1\n";
const PACKED_ENTRY = 16;

// How a chunk is stored.
const STORED = 0, ZLIB = 1, CD_ZLIB = 2;

// The game's index: { console, sha1, files, discs }, each disc with its
// chunks as { first, count, file, offset, length, method }, in order.
function readPackedIndex(buffer) {
  const text = (at, n) => new TextDecoder().decode(new Uint8Array(buffer, at, n));
  const view = new DataView(buffer);
  let at = PACKED_MAGIC.length;
  if (buffer.byteLength < at + 4 || text(0, at) !== PACKED_MAGIC) throw new Error("not the index of a disc hoist packed");
  const head = view.getUint32(at, true);
  const index = JSON.parse(text(at + 4, head));
  at += 4 + head;
  for (const disc of index.discs) {
    let first = 0;
    disc.chunks = Array.from({ length: disc.chunks }, () => {
      const chunk = {
        first, count: view.getUint16(at + 12, true), file: view.getUint8(at + 14),
        offset: Number(view.getBigUint64(at, true)), length: view.getUint32(at + 8, true),
        method: view.getUint8(at + 15),
      };
      first += chunk.count;
      at += PACKED_ENTRY;
      return chunk;
    });
  }
  return index;
}

// A chunk's whole sectors, from its bytes (a Blob) in the data file.
async function unpackChunk(blob, { first, count, method }, sectorSize) {
  if (method > CD_ZLIB) throw new Error(`the chunk at sector ${first} is stored in a way this player doesn't know`);
  const stream = method === STORED ? blob : blob.stream().pipeThrough(new DecompressionStream("deflate"));
  const bytes = new Uint8Array(await new Response(stream).arrayBuffer());
  const out = method === CD_ZLIB ? CdSectors.decode(bytes, first, count) : bytes;
  if (out.length !== count * sectorSize) throw new Error(`the chunk at sector ${first} is damaged`);
  return out;
}

// A CD's raw 2352-byte sectors from what a chunk keeps of them: the sync
// pattern, the position and the error codes (EDC and ECC) are made again.
const CdSectors = (() => {
  const SECTOR = 2352, ECC = 2076;
  // By how a sector is kept: how many bytes of it are.
  const WHOLE = 0, MODE1 = 1, FORM1 = 2, FORM2 = 3;
  const KEPT = [SECTOR, 2048, 4 + 2048, 4 + 2324, 4 + 2324];

  const edcTable = Uint32Array.from({ length: 256 }, (_, v) => {
    for (let bit = 0; bit < 8; bit++) v = (v >>> 1) ^ (v & 1 ? 0xD8018001 : 0);
    return v >>> 0;
  });
  // Twice each byte in the ECC's field, and what three times each came from.
  const twice = Uint8Array.from({ length: 256 }, (_, v) => (v << 1) ^ (v & 0x80 ? 0x11D : 0));
  const third = new Uint8Array(256);
  for (let v = 0; v < 256; v++) third[twice[v] ^ v] = v;

  const putEdc = (s, from, to) => {
    let v = 0;
    for (let i = from; i < to; i++) v = (v >>> 8) ^ edcTable[(v ^ s[i]) & 0xFF];
    for (let i = 0; i < 4; i++) s[to + i] = v >>> (8 * i);
  };
  const putEccPart = (s, to, lines, length, lineStep, step) => {
    const size = lines * length;
    for (let line = 0; line < lines; line++) {
      let at = (line >> 1) * lineStep + (line & 1);
      let sum = 0, weighted = 0;
      for (let i = 0; i < length; i++) {
        const b = s[12 + at];
        at += step;
        if (at >= size) at -= size;
        sum ^= b;
        weighted = twice[weighted] ^ b;
      }
      const first = third[twice[twice[weighted]] ^ sum];
      s[to + line] = first;
      s[to + lines + line] = first ^ sum;
    }
  };
  const putEcc = (s) => {
    putEccPart(s, ECC, 86, 24, 2, 86);
    putEccPart(s, ECC + 172, 52, 43, 86, 88);
  };

  // Makes sector `n` in `s`, which is all zeros, from what was kept of it.
  const rebuild = (s, kind, kept, n) => {
    if (kind === WHOLE) return s.set(kept);
    if (kind === MODE1) s.set(kept, 16);
    else {
      s.set(kept.subarray(0, 4), 16);
      s.set(kept, 20);
      if (kind === FORM1) putEdc(s, 16, 2072);
      if (kind === FORM2) putEdc(s, 16, 2348);
      // Made with the position and mode still zeros.
      if (kind === FORM1) putEcc(s);
    }
    s.fill(0xFF, 1, 11);
    // The first sector is at two seconds.
    const at = n + 150, bcd = (v) => (Math.floor(v / 10) << 4) | v % 10;
    s[12] = bcd(Math.floor(at / 4500));
    s[13] = bcd(Math.floor(at / 75) % 60);
    s[14] = bcd(at % 75);
    s[15] = kind === MODE1 ? 1 : 2;
    if (kind === MODE1) {
      putEdc(s, 0, 2064);
      putEcc(s);
    }
  };

  return {
    // The `count` sectors from number `first`: each one's kind, then what
    // is kept of each. Shorter if `coded` is damaged.
    decode(coded, first, count) {
      const out = new Uint8Array(count * SECTOR);
      let at = count;
      for (let i = 0; i < count; i++) {
        const kept = coded.subarray(at, at + KEPT[coded[i]]);
        if (kept.length !== KEPT[coded[i]]) return out.subarray(0, 0);
        rebuild(out.subarray(i * SECTOR, (i + 1) * SECTOR), coded[i], kept, first + i);
        at += kept.length;
      }
      return at === coded.length ? out : out.subarray(0, 0);
    },
  };
})();
