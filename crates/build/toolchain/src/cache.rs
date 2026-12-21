//! Replays kept between builds. Replaying a recording through the
//! interpreter is most of a build's time, and gives the same [`Trace`] for
//! as long as the recording, the game and the build tool (whose
//! interpreter it is) stay the same. So a build keeps each trace in a file
//! named by a key the caller makes from all three, and replays only the
//! recordings it has no trace for.
//!
//! A trace's RAM snapshots are most of it, and each differs from the one
//! before in a few places, so a snapshot is kept as the 4 KiB chunks that
//! changed.

use hoist_discovery::Loc;
use hoist_discovery::play::{RamImage, RamRoutine, Trace};
use std::collections::HashSet;
use std::path::PathBuf;

const MAGIC: &[u8; 8] = b"hoisttr1";
const CHUNK: usize = 4096;

/// Where traces are kept, and the key of each recording a build replays.
pub struct ReplayCache {
    dir: PathBuf,
    keys: Vec<String>,
}

impl ReplayCache {
    /// `keys[i]` names recording `i`'s trace. Use something that changes
    /// with the recording, the game and the build tool.
    pub fn new(dir: PathBuf, keys: Vec<String>) -> Self {
        ReplayCache { dir, keys }
    }

    fn path(&self, i: usize) -> Option<PathBuf> {
        self.keys
            .get(i)
            .map(|k| self.dir.join(format!("{k}.trace")))
    }

    /// Recording `i`'s trace, if one was kept.
    pub fn load(&self, i: usize) -> Option<Trace> {
        decode(&std::fs::read(self.path(i)?).ok()?)
    }

    /// Keep recording `i`'s trace.
    pub fn store(&self, i: usize, trace: &Trace) -> Result<(), String> {
        let path = self.path(i).ok_or("no key for the recording")?;
        let io = |e: std::io::Error| format!("{}: {e}", path.display());
        std::fs::create_dir_all(&self.dir).map_err(io)?;
        // Written whole and then renamed, so an interrupted build leaves
        // no half a trace.
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, encode(trace)).map_err(io)?;
        std::fs::rename(&tmp, &path).map_err(io)
    }

    /// Remove the traces of recordings that are gone or changed.
    pub fn prune(&self) {
        let keep: HashSet<String> = self.keys.iter().map(|k| format!("{k}.trace")).collect();
        let Ok(files) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for f in files.filter_map(Result::ok) {
            if !keep.contains(&f.file_name().to_string_lossy().into_owned()) {
                let _ = std::fs::remove_file(f.path());
            }
        }
    }
}

struct Writer(Vec<u8>);

impl Writer {
    fn u16(&mut self, v: u16) {
        self.0.extend(v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend(b);
    }
    fn loc(&mut self, l: Loc) {
        self.u16(l.space);
        self.u32(l.addr);
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (a, b) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = b;
        Some(a)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.u32()? as usize;
        Some(self.take(n)?.to_vec())
    }
    fn loc(&mut self) -> Option<Loc> {
        Some(Loc {
            space: self.u16()?,
            addr: self.u32()?,
        })
    }
}

fn encode(t: &Trace) -> Vec<u8> {
    let mut w = Writer(MAGIC.to_vec());
    w.bytes(t.stopped.as_deref().unwrap_or("").as_bytes());
    w.0.push(t.stopped.is_some() as u8);
    let mut executed: Vec<Loc> = t.executed.iter().copied().collect();
    executed.sort();
    w.u32(executed.len() as u32);
    executed.into_iter().for_each(|l| w.loc(l));
    let mut words: Vec<(Loc, u16)> = t.rom_words.iter().copied().collect();
    words.sort();
    w.u32(words.len() as u32);
    for (l, v) in words {
        w.loc(l);
        w.u16(v);
    }
    w.u32(t.ram_code.len() as u32);
    for r in &t.ram_code {
        w.u16(r.addr);
        w.bytes(&r.bytes);
    }
    w.u32(t.images.len() as u32);
    let mut last: &[u8] = &[];
    for image in &t.images {
        w.u32(image.base);
        w.u32(image.bytes.len() as u32);
        w.u32(image.ran.len() as u32);
        image.ran.iter().for_each(|&a| w.u32(a));
        // The chunks that differ from the last snapshot (all of the first).
        let changed: Vec<usize> = (0..image.bytes.len().div_ceil(CHUNK))
            .filter(|&c| {
                let r = c * CHUNK..((c + 1) * CHUNK).min(image.bytes.len());
                last.get(r.clone()) != Some(&image.bytes[r])
            })
            .collect();
        w.u32(changed.len() as u32);
        for c in changed {
            w.u32(c as u32);
            let end = ((c + 1) * CHUNK).min(image.bytes.len());
            w.0.extend(&image.bytes[c * CHUNK..end]);
        }
        last = &image.bytes;
    }
    w.0
}

fn decode(data: &[u8]) -> Option<Trace> {
    let mut r = Reader(data);
    if r.take(MAGIC.len())? != MAGIC {
        return None;
    }
    let stopped = String::from_utf8(r.bytes()?).ok()?;
    let stopped = (r.take(1)?[0] != 0).then_some(stopped);
    let executed = (0..r.u32()?).map(|_| r.loc()).collect::<Option<_>>()?;
    let rom_words = (0..r.u32()?)
        .map(|_| Some((r.loc()?, r.u16()?)))
        .collect::<Option<_>>()?;
    let ram_code = (0..r.u32()?)
        .map(|_| {
            Some(RamRoutine {
                addr: r.u16()?,
                bytes: r.bytes()?,
            })
        })
        .collect::<Option<_>>()?;
    let mut images: Vec<RamImage> = Vec::new();
    for _ in 0..r.u32()? {
        let base = r.u32()?;
        let len = r.u32()? as usize;
        let ran = (0..r.u32()?).map(|_| r.u32()).collect::<Option<_>>()?;
        let mut bytes = match images.last() {
            Some(last) if last.bytes.len() == len => last.bytes.clone(),
            _ => vec![0; len],
        };
        for _ in 0..r.u32()? {
            let c = r.u32()? as usize * CHUNK;
            let end = (c + CHUNK).min(len);
            bytes.get_mut(c..end)?.copy_from_slice(r.take(end - c)?);
        }
        images.push(RamImage { base, bytes, ran });
    }
    r.0.is_empty().then_some(Trace {
        executed,
        ram_code,
        stopped,
        rom_words,
        images,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_round_trip() {
        let mut a = vec![0u8; 3 * CHUNK + 100];
        a[5] = 1;
        let mut b = a.clone();
        b[2 * CHUNK + 7] = 9;
        b[3 * CHUNK + 50] = 3;
        let t = Trace {
            executed: [Loc { space: 0, addr: 4 }, Loc { space: 7, addr: 8 }].into(),
            ram_code: vec![RamRoutine {
                addr: 0xff80,
                bytes: vec![1, 2, 3],
            }],
            stopped: Some("frame 9: oops".into()),
            rom_words: [(Loc { space: 1, addr: 2 }, 0xbeef)].into(),
            images: vec![
                RamImage {
                    base: 0,
                    bytes: a,
                    ran: vec![0x8001_0000],
                },
                RamImage {
                    base: 0,
                    bytes: b,
                    ran: vec![0x8002_0000, 0x8002_0004],
                },
            ],
        };
        let back = decode(&encode(&t)).unwrap();
        assert_eq!(back.executed, t.executed);
        assert_eq!(back.rom_words, t.rom_words);
        assert_eq!(back.stopped, t.stopped);
        assert_eq!(back.ram_code[0].bytes, t.ram_code[0].bytes);
        for (x, y) in back.images.iter().zip(&t.images) {
            assert_eq!((x.base, &x.bytes, &x.ran), (y.base, &y.bytes, &y.ran));
        }
        assert!(decode(&encode(&t)[..40]).is_none());
    }
}
