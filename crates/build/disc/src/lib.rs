//! hoist's disc format: every console's discs in chunks of sectors,
//! compressed one by one, so that a player loads only the pieces a game
//! reads (decision 14). `docs/src/content/docs/reference/disc-format.md`
//! describes it for readers in other languages.
//!
//! A game is one index, which its module has, and a data file for each disc.
//! The index says where each chunk is, so nothing else depends on chunks'
//! sizes or their order.

pub mod cd;
pub mod map;

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use hoist_util::json::{self, Value};
use hoist_util::sha1;
use std::collections::HashMap;
use std::io::{Read, Write};

/// What an index starts with.
pub const MAGIC: &[u8] = b"hoist-disc-1\n";

/// A disc to pack, as a console reads it from a dump.
pub struct Disc<'a> {
    pub sector_size: usize,
    /// The dump's files, by name and size, which `image` has end to end.
    pub files: Vec<(String, u64)>,
    pub image: &'a [u8],
    /// Sectors to a chunk.
    pub chunk: u16,
    /// What else the console knows of it (its tracks, say), for the index.
    pub about: Value,
}

/// How a chunk is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Method {
    /// Its sectors, as they are.
    Stored = 0,
    /// Its sectors, compressed (zlib).
    Zlib = 1,
    /// Its sectors as [`cd::code`] has them, compressed (zlib).
    CdZlib = 2,
}

/// Where a chunk is: an entry of the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    offset: u64,
    length: u32,
    sectors: u16,
    /// Which data file it is in: another disc's, if that has the same.
    file: u8,
    method: u8,
}

impl Entry {
    const SIZE: usize = 16;

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.offset.to_le_bytes());
        out.extend_from_slice(&self.length.to_le_bytes());
        out.extend_from_slice(&self.sectors.to_le_bytes());
        out.extend_from_slice(&[self.file, self.method]);
    }

    fn read(b: &[u8; Entry::SIZE]) -> Entry {
        let n = u128::from_le_bytes(*b);
        Entry {
            offset: n as u64,
            length: (n >> 64) as u32,
            sectors: (n >> 96) as u16,
            file: (n >> 112) as u8,
            method: (n >> 120) as u8,
        }
    }
}

/// A chunk as it is stored, and how.
struct Chunk {
    method: Method,
    bytes: Vec<u8>,
}

/// The sectors from number `first` on, stored in as few bytes as we can.
fn compress(sectors: &[u8], sector_size: usize, first: u32) -> Result<Chunk, String> {
    let zlib = |bytes: &[u8]| {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::best());
        z.write_all(bytes).and_then(|()| z.finish())
    };
    let (method, bytes) = if sector_size == cd::SECTOR {
        (Method::CdZlib, zlib(&cd::code(sectors, first)))
    } else {
        (Method::Zlib, zlib(sectors))
    };
    let bytes = bytes.map_err(|e| format!("compressing: {e}"))?;
    let chunk = if bytes.len() < sectors.len() {
        Chunk { method, bytes }
    } else {
        Chunk {
            method: Method::Stored,
            bytes: sectors.to_vec(),
        }
    };
    // What a player will make of it.
    let count = sectors.len() / sector_size;
    if unpack(&chunk.bytes, chunk.method as u8, sector_size, first, count)? != sectors {
        return Err(format!(
            "the chunk at sector {first} doesn't unpack to itself"
        ));
    }
    Ok(chunk)
}

/// The `count` sectors from number `first` on that a chunk stored by
/// `method` holds.
fn unpack(
    bytes: &[u8],
    method: u8,
    sector_size: usize,
    first: u32,
    count: usize,
) -> Result<Vec<u8>, String> {
    let bad = |why: &str| format!("the chunk at sector {first} is damaged: {why}");
    let whole = count * sector_size;
    let zlib = || {
        let mut out = Vec::new();
        // No chunk unpacks to more than its sectors and their kinds.
        ZlibDecoder::new(bytes)
            .take((whole + count + 1) as u64)
            .read_to_end(&mut out)
            .map_err(|e| bad(&e.to_string()))?;
        Ok::<_, String>(out)
    };
    let out = match method {
        m if m == Method::Stored as u8 => bytes.to_vec(),
        m if m == Method::Zlib as u8 => zlib()?,
        m if m == Method::CdZlib as u8 && sector_size == cd::SECTOR => {
            cd::decode(&zlib()?, first, count).ok_or_else(|| bad("its sectors"))?
        }
        m => return Err(bad(&format!("unknown method {m}"))),
    };
    if out.len() != whole {
        return Err(bad("its size"));
    }
    Ok(out)
}

/// A game to pack.
pub struct Game<'a> {
    /// The console's id.
    pub console: &'a str,
    /// What its files are called, up to their extensions.
    pub name: &'a str,
    /// Its SHA-1, as its modules and library have it: of every disc's image,
    /// end to end.
    pub sha1: &'a str,
    pub discs: &'a [Disc<'a>],
}

impl Game<'_> {
    /// Pack the game: each disc's data goes to `data`, by the disc's number
    /// from 0, in order. Returns the index.
    pub fn pack(
        &self,
        mut data: impl FnMut(usize, &[u8]) -> Result<(), String>,
    ) -> Result<Vec<u8>, String> {
        if self.discs.is_empty() || self.discs.len() > 256 {
            return Err(format!("{} discs", self.discs.len()));
        }
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let mut entries: Vec<Entry> = Vec::new();
        // Chunks stored so far, by what they hold: discs share some, and
        // have empty ones.
        let mut stored: HashMap<([u8; 20], u8), Entry> = HashMap::new();
        let mut sizes = Vec::new();
        let mut discs = Vec::new();
        for (n, disc) in self.discs.iter().enumerate() {
            let bytes = disc.sector_size * disc.chunk as usize;
            if bytes == 0 || disc.image.len() % disc.sector_size != 0 {
                return Err(format!("disc {} is not whole sectors", n + 1));
            }
            let before = entries.len();
            let mut size = 0u64;
            let chunks: Vec<(usize, &[u8])> = disc.image.chunks(bytes).enumerate().collect();
            for batch in chunks.chunks(threads * 16) {
                let pack = |&(i, sectors): &(usize, &[u8])| -> Result<_, String> {
                    let first = i as u32 * disc.chunk as u32;
                    let chunk = compress(sectors, disc.sector_size, first)?;
                    Ok((sha1::digest(&chunk.bytes), chunk))
                };
                let packed = in_parallel(threads, batch, pack);
                for ((_, sectors), packed) in batch.iter().zip(packed) {
                    let (digest, chunk): (_, Chunk) = packed?;
                    let key = (digest, chunk.method as u8);
                    let sectors = (sectors.len() / disc.sector_size) as u16;
                    if let Some(e) = stored.get(&key).filter(|e| e.sectors == sectors) {
                        entries.push(*e);
                        continue;
                    }
                    let e = Entry {
                        offset: size,
                        length: chunk.bytes.len() as u32,
                        sectors,
                        file: n as u8,
                        method: chunk.method as u8,
                    };
                    data(n, &chunk.bytes)?;
                    size += chunk.bytes.len() as u64;
                    stored.insert(key, e);
                    entries.push(e);
                }
            }
            sizes.push(size);
            let files = disc.files.iter().map(|(name, size)| {
                Value::object([
                    ("name", name.as_str().into()),
                    ("size", Value::Number(*size as f64)),
                ])
            });
            discs.push(Value::object([
                ("sector_size", (disc.sector_size as u32).into()),
                (
                    "sectors",
                    ((disc.image.len() / disc.sector_size) as u32).into(),
                ),
                ("chunks", ((entries.len() - before) as u32).into()),
                ("files", Value::Array(files.collect())),
                ("about", disc.about.clone()),
            ]));
        }
        let files = sizes.iter().enumerate().map(|(n, &size)| {
            Value::object([
                ("name", data_name(self.name, n).into()),
                ("size", Value::Number(size as f64)),
            ])
        });
        let head = Value::object([
            ("console", self.console.into()),
            ("sha1", self.sha1.into()),
            ("files", Value::Array(files.collect())),
            ("discs", Value::Array(discs)),
        ])
        .to_string();
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(head.len() as u32).to_le_bytes());
        out.extend_from_slice(head.as_bytes());
        for e in &entries {
            e.write(&mut out);
        }
        Ok(out)
    }
}

/// The data file of disc `n` (from 0) of the game called `name`.
pub fn data_name(name: &str, n: usize) -> String {
    format!("{name}.disc{}", n + 1)
}

/// `f` of each of `items`, in order, on `threads` threads.
fn in_parallel<T: Sync, R: Send>(
    threads: usize,
    items: &[T],
    f: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut done: Vec<(usize, R)> = std::thread::scope(|s| {
        let work = || {
            let mut done = Vec::new();
            loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(item) = items.get(i) else {
                    return done;
                };
                done.push((i, f(item)));
            }
        };
        let threads: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().expect("a packing thread stopped"))
            .collect()
    });
    done.sort_by_key(|&(i, _)| i);
    done.into_iter().map(|(_, r)| r).collect()
}

/// A disc in a packed game.
#[derive(Debug, PartialEq)]
pub struct Packed {
    pub sector_size: usize,
    pub sectors: u32,
    /// The files it was packed from, by name and size.
    pub files: Vec<(String, u64)>,
    /// What else the console knows of it.
    pub about: Value,
    /// First sector and entry of each chunk.
    #[cfg(test)]
    chunks: Vec<(u32, Entry)>,
}

/// A packed game's index.
#[derive(Debug, PartialEq)]
pub struct Index {
    pub console: String,
    pub sha1: String,
    /// The data files, by name and size.
    pub files: Vec<(String, u64)>,
    pub discs: Vec<Packed>,
}

impl Index {
    /// Whether it is what packing `game` would make now, but for its chunks.
    pub fn is_of(&self, game: &Game) -> bool {
        let same = |(p, d): (&Packed, &Disc)| {
            p.sector_size == d.sector_size
                && p.sectors as usize == d.image.len() / d.sector_size
                && p.files == d.files
                && p.about == d.about
        };
        let name = |(n, (name, _)): (usize, &(String, u64))| *name == data_name(game.name, n);
        self.console == game.console
            && self.sha1 == game.sha1
            && self.discs.len() == game.discs.len()
            && self.files.iter().enumerate().all(name)
            && self.discs.iter().zip(game.discs).all(same)
    }

    pub fn read(bytes: &[u8]) -> Result<Index, String> {
        let rest = bytes
            .strip_prefix(MAGIC)
            .ok_or("not the index of a disc hoist packed")?;
        Index::parse(rest).ok_or("the disc's index is damaged".into())
    }

    fn parse(rest: &[u8]) -> Option<Index> {
        let (n, rest) = rest.split_first_chunk::<4>()?;
        let (head, table) = rest.split_at_checked(u32::from_le_bytes(*n) as usize)?;
        let head = json::parse(std::str::from_utf8(head).ok()?).ok()?;
        let (table, []) = table.as_chunks::<{ Entry::SIZE }>() else {
            return None;
        };
        let mut table = table.iter().map(Entry::read);
        let text = |v: &Value, k: &str| Some(v.get(k)?.as_str()?.to_string());
        let files = |v: &Value| -> Option<Vec<(String, u64)>> {
            let files = v.get("files")?.as_array()?.iter();
            files
                .map(|f| Some((text(f, "name")?, f.get("size")?.as_u64()?)))
                .collect()
        };
        let data = files(&head)?;
        let mut discs = Vec::new();
        for d in head.get("discs")?.as_array()? {
            let number = |k: &str| d.get(k)?.as_u64()?.try_into().ok();
            let sectors: u32 = number("sectors")?;
            #[cfg(test)]
            let mut chunks = Vec::new();
            let mut first = 0u32;
            for _ in 0..number("chunks")? {
                let e = table.next()?;
                let end = e.offset.checked_add(e.length as u64)?;
                if e.sectors == 0 || end > data.get(e.file as usize)?.1 {
                    return None;
                }
                #[cfg(test)]
                chunks.push((first, e));
                first = first.checked_add(e.sectors as u32)?;
            }
            discs.push(Packed {
                sector_size: number("sector_size").filter(|&n| n > 0)? as usize,
                sectors: (first == sectors).then_some(sectors)?,
                files: files(d)?,
                about: d.get("about")?.clone(),
                #[cfg(test)]
                chunks,
            });
        }
        table.next().is_none().then_some(Index {
            console: text(&head, "console")?,
            sha1: text(&head, "sha1")?,
            files: data,
            discs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cd::Kind;
    use cd::tests::sector;

    fn disc(sector_size: usize, chunk: u16, image: &[u8]) -> Disc<'_> {
        Disc {
            sector_size,
            files: vec![("a.bin".into(), image.len() as u64)],
            image,
            chunk,
            about: Value::object([("tracks", 1u32.into())]),
        }
    }

    /// Two discs: a CD with every kind of sector and two empty chunks, and
    /// a DVD's sectors, the last chunk short.
    fn images() -> [Vec<u8>; 2] {
        let kinds = [Kind::Mode1, Kind::Form1, Kind::Form2, Kind::Whole];
        let mut cd: Vec<u8> = (0..32)
            .flat_map(|n| sector(kinds[n as usize % 4], n, n))
            .collect();
        cd.resize(48 * cd::SECTOR, 0);
        let dvd = (0..10 * 2048u32).map(|i| (i / 300) as u8).collect();
        [cd, dvd]
    }

    fn discs([cd, dvd]: &[Vec<u8>; 2]) -> Vec<Disc<'_>> {
        vec![disc(cd::SECTOR, 8, cd), disc(2048, 4, dvd)]
    }

    fn pack(discs: &[Disc]) -> (Index, Vec<Vec<u8>>) {
        let mut data = vec![Vec::new(); discs.len()];
        let game = Game {
            console: "ps1",
            name: "Game",
            sha1: "ab",
            discs,
        };
        let index = game
            .pack(|n, bytes| {
                data[n].extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();
        let index = Index::read(&index).unwrap();
        assert!(index.is_of(&game) && !index.is_of(&Game { sha1: "cd", ..game }));
        (index, data)
    }

    fn image(disc: &Packed, data: &[Vec<u8>]) -> Result<Vec<u8>, String> {
        let chunks = disc.chunks.iter().map(|&(first, e)| {
            let bytes = &data[e.file as usize][e.offset as usize..][..e.length as usize];
            let count = e.sectors as usize;
            unpack(bytes, e.method, disc.sector_size, first, count)
        });
        chunks.collect::<Result<Vec<_>, _>>().map(|c| c.concat())
    }

    #[test]
    fn a_game_comes_back_exactly() {
        let images = images();
        let discs = discs(&images);
        let (index, data) = pack(&discs);
        assert_eq!(index.files[1], ("Game.disc2".into(), data[1].len() as u64));
        for (packed, disc) in index.discs.iter().zip(&discs) {
            assert!(image(packed, &data).unwrap() == disc.image);
            assert_eq!(packed.files, disc.files);
        }
        // Both empty chunks are stored once.
        let chunks = &index.discs[0].chunks;
        assert_eq!(chunks[4].1, chunks[5].1);
        let short = index.discs[1].chunks[2];
        assert_eq!((short.0, short.1.sectors), (8, 2));
    }

    #[test]
    fn a_disc_can_share_anothers_chunks() {
        let images = images();
        let mut two = discs(&images);
        two[1] = disc(cd::SECTOR, 8, two[0].image);
        let (index, data) = pack(&two);
        assert!(data[1].is_empty());
        assert!(image(&index.discs[1], &data).unwrap() == two[1].image);
    }

    #[test]
    fn what_does_not_compress_is_stored() {
        let noise = sector(Kind::Whole, 0, 3).to_vec();
        let (index, data) = pack(&[disc(cd::SECTOR, 1, &noise)]);
        assert_eq!(index.discs[0].chunks[0].1.method, Method::Stored as u8);
        assert_eq!(data[0], noise);
    }

    #[test]
    fn damage_is_noticed() {
        let images = images();
        let discs = discs(&images);
        let mut index = Vec::new();
        let game = Game {
            console: "ps1",
            name: "Game",
            sha1: "ab",
            discs: &discs,
        };
        index.extend(game.pack(|_, _| Ok(())).unwrap());
        assert!(Index::read(b"hoist-ps1-boot\n").is_err());
        for cut in [1, 16, 100, index.len() - 20] {
            assert!(Index::read(&index[..index.len() - cut]).is_err(), "{cut}");
        }
        // The first entry: past the file's end, no sectors, no such file.
        let entry = index.len() - Entry::SIZE * (6 + 3);
        for at in [6, 12, 14] {
            let mut bad = index.clone();
            bad[entry + at] = if at == 12 { 0 } else { 0xFF };
            assert!(Index::read(&bad).is_err(), "{at}");
        }
        // Any byte of a compressed chunk.
        let (index, data) = pack(&discs);
        for at in (0..data[0].len()).step_by(997) {
            let mut bad = data.clone();
            bad[0][at] ^= 0x10;
            let back = image(&index.discs[0], &bad);
            assert!(back.is_err(), "{at}");
        }
    }
}
