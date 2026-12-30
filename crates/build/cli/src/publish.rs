//! What a build makes: the folder with all that players need, and nothing
//! else. That is the module, and a data file for each disc of a game on discs
//! ([`hoist_disc`]), whose index and disc map are in the module.
//!
//! Everything is written under other names first, and renamed once all of it
//! is there: a build that fails leaves the last one's files as they were.

use crate::library::beside;
use crate::{at, lock};
use hoist_disc::{Game, Index, data_name};
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};

/// The module's custom sections with a game's index and its disc map.
pub const INDEX: &str = "hoist-index";
pub const MAP: &str = "hoist-discmap";

/// What a module starts with: its magic number and version.
const WASM: &[u8] = b"\0asm\x01\0\0\0";

/// A file written under another name until it is whole.
struct Whole {
    path: PathBuf,
    part: PathBuf,
    file: BufWriter<File>,
}

impl Whole {
    fn create(path: PathBuf) -> Result<Whole, String> {
        let part = beside(&path, "part");
        let file = BufWriter::new(File::create(&part).map_err(at(&part))?);
        Ok(Whole { path, part, file })
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.file.write_all(bytes).map_err(at(&self.part))
    }

    /// Have it on the disk, where a power cut can't leave its name on an
    /// empty file.
    fn sync(&mut self) -> Result<(), String> {
        let synced = self
            .file
            .flush()
            .and_then(|()| self.file.get_ref().sync_all());
        synced.map_err(at(&self.part))
    }

    /// Give it its name.
    fn finish(self) -> Result<(), String> {
        std::fs::rename(&self.part, &self.path).map_err(at(&self.path))
    }
}

impl Drop for Whole {
    fn drop(&mut self) {
        // Not there once it has its name.
        let _ = std::fs::remove_file(&self.part);
    }
}

/// The folder a build publishes to.
pub struct Publish {
    dir: PathBuf,
    /// The game's name, which its files have.
    name: String,
    /// Builds of one game take turns to write its files.
    _lock: File,
}

/// A game's discs, packed.
pub struct Discs {
    index: Vec<u8>,
    /// The files written, unless the ones there already have the same.
    new: Vec<Whole>,
    paths: Vec<PathBuf>,
}

impl Publish {
    pub fn open(dir: &Path, name: &str) -> Result<Publish, String> {
        let lock = lock::dir(dir, || {
            eprintln!("waiting for another build into {} to finish", dir.display());
        })?;
        Ok(Publish {
            dir: dir.to_path_buf(),
            name: name.into(),
            _lock: lock,
        })
    }

    pub fn module(&self) -> PathBuf {
        beside(&self.dir.join(&self.name), "wasm")
    }

    /// Pack the discs of `game`, or take them as they were published.
    pub fn discs(&self, game: &Game) -> Result<Discs, String> {
        let paths: Vec<PathBuf> = (0..game.discs.len())
            .map(|n| self.dir.join(data_name(game.name, n)))
            .collect();
        if let Some(index) = self.published(game, &paths) {
            eprintln!("discs: packed already");
            return Ok(Discs {
                index,
                new: Vec::new(),
                paths,
            });
        }
        let mut new = paths
            .iter()
            .map(|path| Whole::create(path.clone()))
            .collect::<Result<Vec<_>, _>>()?;
        let index = game.pack(|n, bytes| new[n].write(bytes))?;
        let mut size = 0;
        for file in &mut new {
            file.sync()?;
            size += std::fs::metadata(&file.part).map_err(at(&file.part))?.len();
        }
        let before: usize = game.discs.iter().map(|d| d.image.len()).sum();
        eprintln!(
            "discs: packed {before} bytes in {size} ({:.0}%)",
            100.0 * size as f64 / before.max(1) as f64
        );
        Ok(Discs { index, new, paths })
    }

    /// The index in the module that is there, if it is of `game` and so are
    /// the data files at `paths`.
    fn published(&self, game: &Game, paths: &[PathBuf]) -> Option<Vec<u8>> {
        let module = std::fs::read(self.module()).ok()?;
        let bytes = section(&module, INDEX)?;
        let index = Index::read(bytes).ok()?;
        let there = |(path, (_, size)): (&PathBuf, &(String, u64))| {
            std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == *size)
        };
        (index.is_of(game) && paths.iter().zip(&index.files).all(there)).then(|| bytes.to_vec())
    }

    /// Publish the compiled module `wasm`, with the discs and disc map of a
    /// game that has them. Returns each file and its size, the module first.
    pub fn finish(
        self,
        mut wasm: Vec<u8>,
        discs: Option<Discs>,
        map: Option<&str>,
    ) -> Result<Vec<(PathBuf, u64)>, String> {
        let mut files = vec![self.module()];
        let mut new = Vec::new();
        if let Some(discs) = discs {
            add_section(&mut wasm, INDEX, &discs.index);
            files.extend(discs.paths);
            new = discs.new;
        }
        if let Some(map) = map {
            add_section(&mut wasm, MAP, map.as_bytes());
        }
        let mut module = Whole::create(self.module())?;
        module.write(&wasm)?;
        module.sync()?;
        // The module last: it says what the rest is.
        new.push(module);
        for file in new {
            file.finish()?;
        }
        files
            .into_iter()
            .map(|path| {
                let size = std::fs::metadata(&path).map_err(at(&path))?.len();
                Ok((path, size))
            })
            .collect()
    }
}

/// Add the custom section `name`, which holds `bytes`, to a module.
fn add_section(wasm: &mut Vec<u8>, name: &str, bytes: &[u8]) {
    let leb = |mut n: usize| {
        let mut out = Vec::new();
        while n > 0x7F {
            out.push(n as u8 | 0x80);
            n >>= 7;
        }
        out.push(n as u8);
        out
    };
    let name = [&leb(name.len())[..], name.as_bytes()].concat();
    wasm.push(0);
    wasm.extend(leb(name.len() + bytes.len()));
    wasm.extend(name);
    wasm.extend_from_slice(bytes);
}

/// What the custom section `wanted` of a module holds, if it has one.
fn section<'a>(wasm: &'a [u8], wanted: &str) -> Option<&'a [u8]> {
    fn leb<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
        let mut n = 0usize;
        for shift in (0..32).step_by(7) {
            let (&b, rest) = bytes.split_first()?;
            *bytes = rest;
            n |= (b as usize & 0x7F) << shift;
            if b < 0x80 {
                let (part, rest) = bytes.split_at_checked(n)?;
                *bytes = rest;
                return Some(part);
            }
        }
        None
    }
    let mut rest = wasm.strip_prefix(WASM)?;
    while let Some((&id, after)) = rest.split_first() {
        rest = after;
        let mut section = leb(&mut rest)?;
        if id == 0 && leb(&mut section)? == wanted.as_bytes() {
            return Some(section);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Folder;
    use hoist_disc::Disc;
    use hoist_util::json::Value;

    #[test]
    fn sections_are_found_again() {
        let mut wasm = WASM.to_vec();
        wasm.extend([1, 2, 7, 7]);
        let large = vec![3; 70_000];
        add_section(&mut wasm, INDEX, &large);
        add_section(&mut wasm, MAP, b"{}");
        assert_eq!(section(&wasm, INDEX), Some(&large[..]));
        assert_eq!(section(&wasm, MAP), Some(&b"{}"[..]));
        assert_eq!(section(&wasm, "other"), None);
        for cut in [1, 5, 1000] {
            assert_eq!(section(&wasm[..wasm.len() - cut], MAP), None);
        }
        assert_eq!(section(b"not a module", MAP), None);
    }

    #[test]
    fn a_failed_build_leaves_the_last_one() {
        let folder = Folder::new("publish");
        let dir = folder.path("publish");
        let images = [vec![1; 100 * 16], vec![2; 70 * 16], vec![3; 70 * 16]];
        let build = |discs: [usize; 2], works: bool| {
            let disc = |n: usize| Disc {
                sector_size: 16,
                files: vec![(format!("{n}.bin"), images[n].len() as u64)],
                image: &images[n],
                chunk: 8,
                about: Value::Null,
            };
            let game = Game {
                console: "ps1",
                name: "Game (v1.1)",
                sha1: &format!("{discs:?}"),
                discs: &discs.map(disc),
            };
            let publish = Publish::open(&dir, game.name).unwrap();
            let packed = publish.discs(&game).unwrap();
            let new = packed.new.len();
            if works {
                let files = publish.finish(WASM.to_vec(), Some(packed), Some("{}"));
                let files = files.unwrap().into_iter();
                let names: Vec<_> = files
                    .map(|(f, _)| f.file_name().unwrap().to_owned())
                    .collect();
                assert_eq!(
                    names,
                    ["Game (v1.1).wasm", "Game (v1.1).disc1", "Game (v1.1).disc2"]
                );
            }
            new
        };
        let all = || {
            let mut files: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .map(|p| (p.clone(), std::fs::read(p).unwrap()))
                .collect();
            files.sort();
            files
        };
        assert_eq!(build([0, 1], true), 2);
        let first = all();
        assert_eq!(first.len(), 3);
        // Discs that haven't changed aren't packed again.
        assert_eq!(build([0, 1], true), 0);
        assert!(all() == first);
        assert_eq!(build([0, 2], false), 2);
        assert!(all() == first);
        assert_eq!(build([0, 2], true), 2);
        assert!(all() != first);
        // Nor are they taken for the same with one gone or cut short.
        std::fs::write(dir.join("Game (v1.1).disc2"), "").unwrap();
        assert_eq!(build([0, 2], true), 2);
    }
}
