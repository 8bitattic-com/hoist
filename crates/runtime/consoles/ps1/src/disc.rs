//! The discs: their tables of contents, where their sectors come from, and
//! the boot pack a module embeds.
//!
//! A disc is too big to embed in a module, so the host supplies its
//! sectors as the game asks for them ([`Sectors::Host`]). A build reads them
//! from the image itself ([`Sectors::Image`]). A disc's image is every
//! track's file in order, as raw 2352-byte sectors, so a sector's number
//! (its LBA) is its offset in the image over 2352, and LBA 0 is the disc's
//! `00:02:00`. A game on several discs has every disc's image end to end.
//!
//! Gaps a cue sheet adds with `PREGAP` and `POSTGAP` are not in the files:
//! they read as silence, and sectors after them are that much further into
//! the disc than into its image.

use hoist_util::json::{self, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// Bytes in a raw sector.
pub const SECTOR: usize = 2352;
/// Sectors before LBA 0: the two-second lead-in.
pub const LEAD_IN: u32 = 150;
/// Sectors a host is asked for at once.
pub const BATCH: u32 = 16;
/// Sectors kept from the host.
const CACHED: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub number: u8,
    pub audio: bool,
    /// LBA of the track's index 0, its pregap: `start` if it has none.
    pub pregap: u32,
    /// LBA of the track's index 1.
    pub start: u32,
}

/// Where the drive's head is, as the disc's subchannel Q says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub track: u8,
    /// 0 in a track's pregap, 1 after.
    pub index: u8,
    /// Time from index 1, counting down to it in the pregap.
    pub relative: (u8, u8, u8),
    pub absolute: (u8, u8, u8),
}

/// One of the files the image is made of, as a host opens them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFile {
    pub name: String,
    pub size: u64,
}

/// Silent sectors on the disc that its image doesn't hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    /// LBA of the first.
    pub at: u32,
    pub len: u32,
}

/// What a module knows about its disc, besides its sectors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscInfo {
    pub tracks: Vec<Track>,
    /// Sectors on the disc: its image's, and its gaps'.
    pub sectors: u32,
    /// Gaps not in the image, in order.
    pub gaps: Vec<Gap>,
    /// Sectors whose subchannel Q fails its checksum, in order: LibCrypt
    /// keeps a protected game's key in which ones do.
    pub bad_q: Vec<u32>,
    pub files: Vec<MediaFile>,
    /// Which region's console the disc is licensed for, as the drive reports
    /// it: `SCEA` (America), `SCEE` (Europe) or `SCEI` (Japan).
    pub licence: String,
}

impl DiscInfo {
    /// A European disc, for a PAL console.
    pub fn is_pal(&self) -> bool {
        self.licence == "SCEE"
    }

    /// Sectors in the image: the disc's, less its gaps.
    pub fn image_sectors(&self) -> u32 {
        self.sectors - self.gaps.iter().map(|g| g.len).sum::<u32>()
    }

    /// Which of the image's sectors is the disc's sector `lba`, or `None`
    /// in a gap.
    pub fn image_sector(&self, lba: u32) -> Option<u32> {
        let mut before = 0;
        for g in &self.gaps {
            if lba < g.at {
                break;
            }
            if lba < g.at + g.len {
                return None;
            }
            before += g.len;
        }
        Some(lba - before)
    }

    /// The track holding `lba`. A track's pregap is its own.
    pub fn track_at(&self, lba: u32) -> &Track {
        self.tracks
            .iter()
            .rev()
            .find(|t| t.pregap <= lba)
            .unwrap_or(&self.tracks[0])
    }

    /// The position the drive has from subchannel Q with the head at `lba`:
    /// that of the last sector up to there whose Q passes its checksum, as
    /// the drive ignores the others.
    pub fn position(&self, mut lba: u32) -> Position {
        while lba > 0 && self.bad_q.binary_search(&lba).is_ok() {
            lba -= 1;
        }
        let t = self.track_at(lba);
        Position {
            track: t.number,
            index: (lba >= t.start) as u8,
            relative: minutes(lba.abs_diff(t.start)),
            absolute: msf(lba),
        }
    }

    /// All of it, as a pack has it.
    pub fn to_json(&self) -> Value {
        Value::object([
            ("sectors", self.sectors.into()),
            (
                "gaps",
                Value::Array(
                    self.gaps
                        .iter()
                        .map(|g| Value::Array(vec![g.at.into(), g.len.into()]))
                        .collect(),
                ),
            ),
            (
                "bad_q",
                Value::Array(self.bad_q.iter().map(|&s| s.into()).collect()),
            ),
            ("licence", self.licence.as_str().into()),
            (
                "tracks",
                Value::Array(
                    self.tracks
                        .iter()
                        .map(|t| {
                            Value::object([
                                ("number", (t.number as u32).into()),
                                ("audio", t.audio.into()),
                                ("pregap", t.pregap.into()),
                                ("start", t.start.into()),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "files",
                Value::Array(
                    self.files
                        .iter()
                        .map(|f| {
                            Value::object([
                                ("name", f.name.as_str().into()),
                                ("size", Value::Number(f.size as f64)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }

    fn from_json(v: &Value) -> Option<DiscInfo> {
        let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
        let tracks = v
            .get("tracks")?
            .as_array()?
            .iter()
            .map(|t| {
                let start = num(t, "start")? as u32;
                Some(Track {
                    number: num(t, "number")? as u8,
                    audio: t.get("audio") == Some(&Value::Bool(true)),
                    pregap: num(t, "pregap").map_or(start, |p| p as u32),
                    start,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let files = v
            .get("files")?
            .as_array()?
            .iter()
            .map(|f| {
                Some(MediaFile {
                    name: f.get("name")?.as_str()?.to_string(),
                    size: num(f, "size")?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        if tracks.is_empty() {
            return None;
        }
        let gaps = match v.get("gaps") {
            None => Vec::new(),
            Some(g) => g
                .as_array()?
                .iter()
                .map(|g| match g.as_array()? {
                    [at, len] => Some(Gap {
                        at: at.as_u64()? as u32,
                        len: len.as_u64()? as u32,
                    }),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?,
        };
        let bad_q = match v.get("bad_q") {
            None => Vec::new(),
            Some(s) => s
                .as_array()?
                .iter()
                .map(|s| Some(s.as_u64()? as u32))
                .collect::<Option<Vec<_>>>()?,
        };
        Some(DiscInfo {
            tracks,
            sectors: num(v, "sectors")? as u32,
            gaps,
            bad_q,
            files,
            licence: v.get("licence")?.as_str()?.to_string(),
        })
    }
}

/// An absolute disc position as minutes, seconds and frames (sectors).
pub fn msf(lba: u32) -> (u8, u8, u8) {
    minutes(lba + LEAD_IN)
}

/// A count of sectors as minutes, seconds and frames.
fn minutes(sectors: u32) -> (u8, u8, u8) {
    (
        (sectors / 4500) as u8,
        (sectors / 75 % 60) as u8,
        (sectors % 75) as u8,
    )
}

pub fn lba_of_msf(m: u8, s: u8, f: u8) -> u32 {
    (m as u32 * 60 + s as u32) * 75 + f as u32
}

pub const fn bcd(x: u8) -> u8 {
    (x / 10) << 4 | (x % 10)
}

pub const fn from_bcd(x: u8) -> u8 {
    (x >> 4) * 10 + (x & 15)
}

/// Where the disc's sectors come from.
pub enum Sectors {
    /// Every disc's image, in memory (a build), and where this disc's starts.
    Image(Arc<[u8]>, usize),
    /// The host, sector by sector (a module).
    Host(HostSectors),
}

#[derive(Default)]
pub struct HostSectors {
    cache: HashMap<u32, Box<[u8]>>,
    order: VecDeque<u32>,
    /// What the game waits for: `(first, count)`.
    pub wanted: Option<(u32, u32)>,
}

/// The disc in the drive.
pub struct Disc {
    /// Which of the game's discs it is, from 0.
    pub number: usize,
    pub info: DiscInfo,
    pub sectors: Sectors,
}

/// Every disc of the game, to put in the drive.
#[derive(Default)]
pub struct Discs {
    pub infos: Vec<DiscInfo>,
    /// Every disc's image, end to end (a build), or none (the host
    /// supplies sectors).
    image: Option<Arc<[u8]>>,
}

impl Discs {
    /// The discs of a pack, with what followed it: their images, or nothing.
    pub fn new(infos: Vec<DiscInfo>, data: &[u8]) -> Discs {
        let image = (!data.is_empty()).then(|| Arc::from(data));
        Discs { infos, image }
    }

    /// Disc `n`, with nothing of it read yet.
    pub fn disc(&self, n: usize) -> Option<Disc> {
        let info = self.infos.get(n)?.clone();
        let sectors = match &self.image {
            Some(data) => Sectors::Image(data.clone(), image_start(&self.infos, n)),
            None => Sectors::Host(HostSectors::default()),
        };
        Some(Disc {
            number: n,
            info,
            sectors,
        })
    }
}

/// Where disc `n`'s image starts in every disc's, end to end.
pub fn image_start(infos: &[DiscInfo], n: usize) -> usize {
    infos[..n.min(infos.len())]
        .iter()
        .map(|d| d.image_sectors() as usize * SECTOR)
        .sum()
}

static BLANK: [u8; SECTOR] = [0; SECTOR];

impl Disc {
    /// The raw sector at `lba`, or `None` when the host has not supplied it
    /// yet (it is then asked for). Gaps, and past the end of the disc, read
    /// as zeros.
    pub fn sector(&mut self, lba: u32) -> Option<&[u8]> {
        let Some(n) = self
            .info
            .image_sector(lba)
            .filter(|_| lba < self.info.sectors)
        else {
            return Some(&BLANK);
        };
        let image = self.info.image_sectors();
        match &mut self.sectors {
            Sectors::Image(data, start) => {
                let at = *start + n as usize * SECTOR;
                Some(data.get(at..at + SECTOR).unwrap_or(&BLANK))
            }
            Sectors::Host(h) => {
                if !h.cache.contains_key(&n) {
                    h.wanted = Some((n, BATCH.min(image.saturating_sub(n)).max(1)));
                    return None;
                }
                h.cache.get(&n).map(|s| &s[..])
            }
        }
    }

    /// The host supplies the image's sectors from `first`.
    pub fn supply(&mut self, first: u32, data: &[u8]) {
        if let Sectors::Host(h) = &mut self.sectors {
            for (i, s) in data.as_chunks::<SECTOR>().0.iter().enumerate() {
                let lba = first + i as u32;
                if h.cache.insert(lba, Box::new(*s) as Box<[u8]>).is_none() {
                    h.order.push_back(lba);
                }
            }
            while h.order.len() > CACHED {
                if let Some(old) = h.order.pop_front() {
                    h.cache.remove(&old);
                }
            }
            if h.wanted.is_some_and(|(w, _)| h.cache.contains_key(&w)) {
                h.wanted = None;
            }
        }
    }

    /// The image's sectors the game waits for, `(first, count)`.
    pub fn wanted(&self) -> Option<(u32, u32)> {
        match &self.sectors {
            Sectors::Host(h) => h.wanted,
            Sectors::Image(..) => None,
        }
    }
}

/// What a module embeds in place of a ROM: the BIOS, and what it knows of
/// the game's discs. A build's image is the same with every disc's sectors
/// after, end to end.
pub struct BootPack {
    pub bios: Vec<u8>,
    pub discs: Vec<DiscInfo>,
}

const MAGIC: &[u8] = b"hoist-ps1-boot\n";

impl BootPack {
    /// The pack, followed by `data` (each disc's sectors in turn, or nothing).
    pub fn write(&self, data: &[&[u8]]) -> Vec<u8> {
        let meta = Value::object([(
            "discs",
            Value::Array(self.discs.iter().map(DiscInfo::to_json).collect()),
        )])
        .to_string();
        let size: usize = data.iter().map(|d| d.len()).sum();
        let mut out = Vec::with_capacity(MAGIC.len() + 8 + meta.len() + self.bios.len() + size);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(meta.len() as u32).to_le_bytes());
        out.extend_from_slice(meta.as_bytes());
        out.extend_from_slice(&(self.bios.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.bios);
        for d in data {
            out.extend_from_slice(d);
        }
        out
    }

    /// Read a pack. Returns it and what follows (the discs' sectors, if any).
    pub fn read(bytes: &[u8]) -> Result<(BootPack, &[u8]), String> {
        let rest = bytes
            .strip_prefix(MAGIC)
            .ok_or("not a PlayStation boot pack")?;
        fn take(rest: &[u8]) -> Option<(usize, &[u8])> {
            let n = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
            Some((n, &rest[4..]))
        }
        let bad = || "damaged PlayStation boot pack".to_string();
        let (n, rest) = take(rest).ok_or_else(bad)?;
        let meta = std::str::from_utf8(rest.get(..n).ok_or_else(bad)?).map_err(|_| bad())?;
        let discs = json::parse(meta)?
            .get("discs")
            .and_then(Value::as_array)
            .and_then(|d| {
                d.iter()
                    .map(DiscInfo::from_json)
                    .collect::<Option<Vec<_>>>()
            })
            .filter(|d| !d.is_empty())
            .ok_or_else(bad)?;
        let (n, rest) = take(&rest[meta.len()..]).ok_or_else(bad)?;
        let bios = rest.get(..n).ok_or_else(bad)?.to_vec();
        Ok((BootPack { bios, discs }, &rest[n..]))
    }

    /// Whether `bytes` start like a pack.
    pub fn is(bytes: &[u8]) -> bool {
        bytes.starts_with(MAGIC)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions() {
        assert_eq!(msf(0), (0, 2, 0));
        assert_eq!(lba_of_msf(0, 2, 0), LEAD_IN);
        assert_eq!(bcd(59), 0x59);
        assert_eq!(from_bcd(0x59), 59);
    }

    #[test]
    fn pack_round_trip() {
        let pack = BootPack {
            bios: vec![1, 2, 3],
            discs: vec![DiscInfo {
                tracks: vec![
                    Track {
                        number: 1,
                        audio: false,
                        pregap: 0,
                        start: 0,
                    },
                    Track {
                        number: 2,
                        audio: true,
                        pregap: 850,
                        start: 1000,
                    },
                ],
                sectors: 2000,
                gaps: vec![],
                bad_q: vec![1200, 1201],
                files: vec![MediaFile {
                    name: "a.bin".into(),
                    size: 2000 * SECTOR as u64,
                }],
                licence: "SCEA".into(),
            }],
        };
        let bytes = pack.write(&[&[9], &[9]]);
        let (back, rest) = BootPack::read(&bytes).unwrap();
        assert_eq!(back.bios, pack.bios);
        assert_eq!(back.discs, pack.discs);
        assert_eq!(rest, &[9, 9]);
        let disc = &back.discs[0];
        assert_eq!(disc.track_at(1500).number, 2);
        // In track 2's pregap: index 0, counting down to index 1.
        let p = disc.position(925);
        assert_eq!((p.track, p.index, p.relative), (2, 0, (0, 1, 0)));
        let p = disc.position(1075);
        assert_eq!((p.track, p.index, p.relative), (2, 1, (0, 1, 0)));
    }

    /// LibCrypt: the drive keeps the position of the last sector whose Q
    /// passes its checksum.
    #[test]
    fn positions_skip_sectors_with_a_bad_q() {
        let info = DiscInfo {
            tracks: vec![Track {
                number: 1,
                audio: false,
                pregap: 0,
                start: 0,
            }],
            sectors: 100,
            gaps: vec![],
            bad_q: vec![0, 20, 25, 26],
            files: vec![],
            licence: String::new(),
        };
        let at = |lba| {
            let (m, s, f) = info.position(lba).absolute;
            lba_of_msf(m, s, f) - LEAD_IN
        };
        let seen: Vec<u32> = [0, 19, 20, 21, 24, 25, 26, 27].map(at).to_vec();
        assert_eq!(seen, vec![0, 19, 19, 21, 24, 24, 24, 27]);
    }

    #[test]
    fn host_supplies_sectors() {
        let mut d = Disc {
            number: 0,
            info: DiscInfo {
                tracks: vec![Track {
                    number: 1,
                    audio: false,
                    pregap: 0,
                    start: 0,
                }],
                sectors: 100,
                gaps: vec![],
                bad_q: vec![],
                files: vec![],
                licence: "SCEA".into(),
            },
            sectors: Sectors::Host(HostSectors::default()),
        };
        assert!(d.sector(5).is_none());
        assert_eq!(d.wanted(), Some((5, BATCH)));
        d.supply(5, &vec![7u8; SECTOR * 2]);
        assert_eq!(d.wanted(), None);
        assert_eq!(d.sector(6).unwrap()[0], 7);
        assert_eq!(d.sector(500).unwrap()[0], 0);
    }

    #[test]
    fn discs_end_to_end() {
        let info = |sectors| DiscInfo {
            tracks: vec![Track {
                number: 1,
                audio: false,
                pregap: 0,
                start: 0,
            }],
            sectors,
            gaps: vec![],
            bad_q: vec![],
            files: vec![],
            licence: "SCEE".into(),
        };
        let mut image = vec![1u8; 2 * SECTOR];
        image.extend(vec![2u8; 3 * SECTOR]);
        let discs = Discs::new(vec![info(2), info(3)], &image);
        let mut second = discs.disc(1).unwrap();
        assert_eq!(second.number, 1);
        assert_eq!(second.sector(0).unwrap()[0], 2);
        assert_eq!(second.sector(2).unwrap()[SECTOR - 1], 2);
        assert_eq!(second.sector(3).unwrap()[0], 0);
        assert!(discs.disc(2).is_none());
        // Without images, the host supplies each disc's sectors.
        let host = Discs::new(vec![info(2), info(3)], &[]);
        assert!(host.disc(1).unwrap().sector(0).is_none());
    }
}
