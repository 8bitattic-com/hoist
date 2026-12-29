//! `hoist pack` and `hoist unpack`: a game's discs in hoist's own format
//! ([`hoist_disc`]), and back.

use crate::{consoles, flag, game_path, library, option, rom_arg};
use hoist_disc::{Game, Index, data_name};
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The folder to write to: the `-o` option's, made if need be, or the one
/// `beside` is in.
fn folder(out: Option<String>, beside: &Path) -> Result<PathBuf, String> {
    let Some(dir) = out else {
        return Ok(beside.parent().unwrap_or(Path::new("")).to_path_buf());
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("{dir}: {e}"))?;
    Ok(dir.into())
}

fn at(path: &Path) -> impl Fn(std::io::Error) -> String {
    move |e| format!("{}: {e}", path.display())
}

/// A file written under another name until it is whole.
struct Whole {
    path: PathBuf,
    part: PathBuf,
    file: BufWriter<File>,
}

impl Whole {
    fn create(path: PathBuf) -> Result<Whole, String> {
        let part = library::beside(&path, "part");
        let file = BufWriter::new(File::create(&part).map_err(at(&part))?);
        Ok(Whole { path, part, file })
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.file.write_all(bytes).map_err(at(&self.part))
    }

    /// Give it its name, once every file of the game is written.
    fn finish(mut self) -> Result<PathBuf, String> {
        self.file.flush().map_err(at(&self.part))?;
        std::fs::rename(&self.part, &self.path).map_err(at(&self.path))?;
        Ok(std::mem::take(&mut self.path))
    }
}

impl Drop for Whole {
    fn drop(&mut self) {
        // Not there once it has its name.
        let _ = std::fs::remove_file(&self.part);
    }
}

pub fn pack(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let out = option(&mut args, "-o")?;
    let json = flag(&mut args, "--json");
    let path = rom_arg(args)?;
    let (console, discs) = consoles::ALL
        .into_iter()
        .find_map(|c| Some((c, c.discs(Path::new(&path))?)))
        .ok_or_else(|| format!("{path}: not a game on discs (a .cue, or an .m3u of them)"))?;
    let discs = discs?;
    let game = game_path(&path)?;
    let dir = folder(out, &game)?;
    let name = game.file_name().unwrap_or_default().to_string_lossy();
    let game = Game {
        console: console.id(),
        name: &name,
        discs: &discs,
    };
    let mut files = (0..discs.len())
        .map(|n| Whole::create(dir.join(data_name(&name, n))))
        .collect::<Result<Vec<_>, _>>()?;
    let index = game.pack(|n, bytes| files[n].write(bytes))?;
    let mut index_file = Whole::create(library::beside(&dir.join(&*name), "index"))?;
    index_file.write(&index)?;
    // The index last: with it there, the rest is.
    files.push(index_file);
    let mut written = Vec::new();
    for file in files {
        let path = file.finish()?;
        let size = std::fs::metadata(&path).map_err(at(&path))?.len();
        eprintln!("wrote {} ({size} bytes)", path.display());
        written.push((path, size));
    }
    let before: usize = discs.iter().map(|d| d.image.len()).sum();
    let after: u64 = written.iter().map(|(_, size)| size).sum();
    eprintln!(
        "packed {before} bytes in {after} ({:.0}%)",
        100.0 * after as f64 / before.max(1) as f64
    );
    eprintln!("note: these files are the game; do not share or commit them");
    if json {
        use hoist_util::json::Value;
        let written = written.iter().map(|(path, size)| {
            Value::object([
                ("file", path.display().to_string().into()),
                ("bytes", Value::Number(*size as f64)),
            ])
        });
        let done = Value::object([
            ("ok", true.into()),
            ("hoist", hoist_core::VERSION.into()),
            ("console", game.console.into()),
            ("sha1", game.sha1().into()),
            ("files", Value::Array(written.collect())),
        ]);
        println!("{done}");
    }
    Ok(ExitCode::SUCCESS)
}

pub fn unpack(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let out = option(&mut args, "-o")?;
    let path = PathBuf::from(rom_arg(args)?);
    let index = Index::read(&std::fs::read(&path).map_err(at(&path))?)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let dir = folder(out, &path)?;
    let mut data = Vec::new();
    for (name, size) in &index.files {
        let path = path.with_file_name(plain(name)?);
        let file = File::open(&path).map_err(at(&path))?;
        let there = file.metadata().map_err(at(&path))?.len();
        if there != *size {
            return Err(format!(
                "{}: {there} bytes, and the index has {size}",
                path.display()
            ));
        }
        data.push((path, file));
    }
    for disc in &index.discs {
        let mut chunks = disc.unpack(|file, offset, length| {
            let mut bytes = vec![0; length];
            let (path, file) = &data[file];
            file.read_exact_at(&mut bytes, offset).map_err(at(path))?;
            Ok(bytes)
        });
        // The files are the disc's sectors in turn.
        let mut held = Vec::new();
        for (name, size) in &disc.files {
            let path = dir.join(plain(name)?);
            if path.exists() {
                return Err(format!("{} is already there", path.display()));
            }
            let mut file = Whole::create(path)?;
            let mut left = *size;
            while left > 0 {
                if held.is_empty() {
                    held = chunks.next().ok_or("the discs' files are too big")??;
                }
                let n = held.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                file.write(&held[..n])?;
                held.drain(..n);
                left -= n as u64;
            }
            eprintln!("wrote {} ({size} bytes)", file.finish()?.display());
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `name`, if it is only a file's name: an index doesn't choose folders.
fn plain(name: &str) -> Result<&str, String> {
    let path = Path::new(name);
    if path.file_name().is_some_and(|f| f == name) {
        Ok(name)
    } else {
        Err(format!("the index names a file elsewhere: {name}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_game_on_two_discs_there_and_back() {
        let dir = std::env::temp_dir().join(format!("hoist-pack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| dir.join(name);
        let arg = |name: &str| file(name).display().to_string();
        let bin = |n: usize, seed: usize| -> Vec<u8> {
            (0..n * 2352).map(|i| (i / 700 * seed) as u8).collect()
        };
        let bins = [
            ("a (Track 1).bin", bin(100, 3)),
            ("a (Track 2).bin", bin(30, 5)),
            ("b.bin", bin(70, 7)),
        ];
        for (name, bytes) in &bins {
            std::fs::write(file(name), bytes).unwrap();
        }
        let track = |name: &str, n: u32, kind: &str| {
            format!("FILE \"{name}\" BINARY\nTRACK 0{n} {kind}\nINDEX 01 00:00:00\n")
        };
        let a = track(bins[0].0, 1, "MODE2/2352") + &track(bins[1].0, 2, "AUDIO");
        std::fs::write(file("a.cue"), a).unwrap();
        std::fs::write(file("b.cue"), track("b.bin", 1, "MODE2/2352")).unwrap();
        std::fs::write(file("Game (USA).m3u"), "a.cue\nb.cue\n").unwrap();
        std::fs::write(file("game.gb"), "").unwrap();

        assert!(pack(&[arg("game.gb")]).is_err());
        let _ = pack(&[arg("Game (USA).m3u"), "-o".into(), arg("packed")]).unwrap();
        let mut names: Vec<_> = std::fs::read_dir(file("packed"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["Game (USA).disc1", "Game (USA).disc2", "Game (USA).index"]
        );
        let back = || unpack(&[arg("packed/Game (USA).index"), "-o".into(), arg("back")]);
        let _ = back().unwrap();
        for (name, bytes) in &bins {
            assert!(std::fs::read(file("back").join(name)).unwrap() == *bytes);
        }
        // It never writes over a file.
        assert!(back().unwrap_err().contains("already there"));
        std::fs::write(file("packed/Game (USA).disc2"), "").unwrap();
        assert!(back().unwrap_err().contains("the index has"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(plain("../a.bin").is_err() && plain("/a.bin").is_err() && plain("..").is_err());
        assert_eq!(plain("a (1).bin"), Ok("a (1).bin"));
    }
}
