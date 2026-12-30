//! Finding a game: its files in its folder, and the BIOS its console needs.

use crate::rom::Rom;
use crate::{at, consoles};
use hoist_toolchain::Firmware;
use hoist_util::sha1;
use std::path::{Path, PathBuf};

/// The extensions of ROMs. A `.bin` is one too, unless a cue sheet is there.
const ROMS: [&str; 14] = [
    "gb", "gbc", "nes", "sfc", "smc", "sms", "gg", "md", "gen", "z64", "v64", "n64", "gba", "bin",
];

/// Most bytes of a file that may be a BIOS.
const MAX_BIOS: u64 = 16 << 20;

/// A game's files.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    /// Its ROM, or playlist, or each disc's cue sheet in order.
    pub files: Vec<PathBuf>,
    /// What the files hoist makes of it are called, up to their extensions.
    /// For No-Intro and Redump dumps it is the game's full name.
    pub name: String,
    /// The folder it is in, with `bios`, `misses`, `library` and `publish`.
    pub folder: PathBuf,
}

/// The game at `path`: its folder, or its ROM, cue sheet or playlist.
pub fn find(path: &str) -> Result<Found, String> {
    let path = Path::new(path);
    if !std::fs::metadata(path).map_err(at(path))?.is_dir() {
        return Ok(Found {
            files: vec![path.to_path_buf()],
            name: stem(path)?,
            folder: match path.parent() {
                Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
                _ => ".".into(),
            },
        });
    }
    let mut all = Vec::new();
    for item in std::fs::read_dir(path).map_err(at(path))? {
        let file = item.map_err(at(path))?.path();
        if file.is_file() {
            all.push(file);
        }
    }
    all.sort();
    let of = |extensions: &[&str]| -> Vec<PathBuf> {
        let is = |f: &&PathBuf| {
            let e = f.extension().unwrap_or_default().to_ascii_lowercase();
            extensions.iter().any(|x| e == *x)
        };
        all.iter().filter(is).cloned().collect()
    };
    let folder = path.to_path_buf();
    // What says most of a game first: a disc's cue sheet is by its .bin.
    for files in [of(&["m3u"]), of(&["cue"]), of(&ROMS)] {
        match &files[..] {
            [] => {}
            [file] => {
                let name = stem(file)?;
                return Ok(Found {
                    files,
                    name,
                    folder,
                });
            }
            _ => {
                let (files, name) = discs(&files).map_err(at(path))?;
                return Ok(Found {
                    files,
                    name,
                    folder,
                });
            }
        }
    }
    Err(at(path)("no game in this folder"))
}

/// The cue sheets of one game on several discs, in order, and its name.
/// `Game (Disc 1).cue` and `Game (Disc 2).cue` are `Game`.
fn discs(files: &[PathBuf]) -> Result<(Vec<PathBuf>, String), String> {
    let numbered = |file: &PathBuf| {
        let stem = stem(file).ok()?;
        let (before, rest) = stem.split_once(" (Disc ")?;
        let (number, after) = rest.split_once(')')?;
        let is_cue = file.extension()?.eq_ignore_ascii_case("cue");
        let number: usize = number.parse().ok().filter(|_| is_cue)?;
        Some((format!("{before}{after}"), number, file.clone()))
    };
    let mut discs: Vec<_> = files.iter().filter_map(numbered).collect();
    discs.sort_by_key(|&(_, number, _)| number);
    if discs.len() < files.len() || discs.iter().any(|(name, ..)| *name != discs[0].0) {
        let names: Vec<_> = files
            .iter()
            .filter_map(|f| Some(f.file_name()?.to_string_lossy()))
            .collect();
        return Err(format!(
            "several games, so give the file of one: {}",
            names.join(", ")
        ));
    }
    if let Some(n) = (0..discs.len()).find(|&n| discs[n].1 != n + 1) {
        return Err(match discs[n].1 {
            m if m > n + 1 => format!("disc {} of the game is missing", n + 1),
            m => format!("two of the cue sheets are disc {m}"),
        });
    }
    let name = discs[0].0.clone();
    Ok((discs.into_iter().map(|(.., file)| file).collect(), name))
}

fn stem(file: &Path) -> Result<String, String> {
    let stem = file.file_stem().ok_or("not a file").map_err(at(file))?;
    let stem = stem.to_str().ok_or("its name isn't UTF-8");
    Ok(stem.map_err(at(file))?.to_string())
}

/// A console's BIOS.
pub struct Bios {
    pub bytes: Vec<u8>,
    pub sha1: String,
    /// Whether we picked it, from a folder.
    pub picked: bool,
}

/// The game's ROM, and the BIOS with it if its console needs one: the file
/// `bios`, or the best in the folder `bios`, which is the game's own if it
/// isn't given. `learned` is the SHA-1 of the one its library was learned
/// with.
pub fn read(
    game: &Found,
    bios: Option<&str>,
    learned: Option<&str>,
) -> Result<(Rom, Option<Bios>), String> {
    let needed = consoles::ALL
        .iter()
        .find_map(|c| c.firmware(&game.files))
        .transpose()?;
    let bios = match needed {
        Some(needed) => {
            let bios = choose(&needed, game, bios, learned)?;
            if learned.is_some_and(|l| l != bios.sha1) {
                eprintln!(
                    "warning: the library was learned with another BIOS, SHA-1 {}",
                    learned.unwrap_or_default()
                );
            }
            Some(bios)
        }
        None => None,
    };
    let bytes = bios.as_ref().map(|b| &b.bytes[..]);
    for c in consoles::ALL {
        if let Some(loaded) = c.load(&game.files, bytes) {
            let (image, data) = loaded?;
            return Ok((Rom::with_data(image, data), bios));
        }
    }
    let path = &game.files[0];
    Ok((Rom::new(std::fs::read(path).map_err(at(path))?), bios))
}

fn choose(
    needed: &Firmware,
    game: &Found,
    given: Option<&str>,
    learned: Option<&str>,
) -> Result<Bios, String> {
    let own = game.folder.join("bios");
    let dir = given.map_or(own.as_path(), Path::new);
    let needs = |why: &str| {
        format!(
            "the game needs a {}, and {why}: put one there, or give its file or folder with --bios",
            needed.name
        )
    };
    match std::fs::metadata(dir) {
        Err(e) if given.is_none() && e.kind() == std::io::ErrorKind::NotFound => {
            return Err(needs(&format!("there is no {}", dir.display())));
        }
        Err(e) => return Err(at(dir)(e)),
        // Whatever it is: the user says so.
        Ok(about) if !about.is_dir() => {
            let bytes = std::fs::read(dir).map_err(at(dir))?;
            eprintln!("BIOS: {}", dir.display());
            return Ok(Bios {
                sha1: sha1::hex_digest(&bytes),
                bytes,
                picked: false,
            });
        }
        Ok(_) => {}
    }
    let mut fits: Vec<(String, PathBuf, Bios)> = Vec::new();
    for item in std::fs::read_dir(dir).map_err(at(dir))? {
        let path = item.map_err(at(dir))?.path();
        let about = std::fs::metadata(&path).map_err(at(&path))?;
        if !about.is_file() || about.len() > MAX_BIOS {
            continue;
        }
        let bytes = std::fs::read(&path).map_err(at(&path))?;
        if let Some(version) = (needed.version)(&bytes) {
            let sha1 = sha1::hex_digest(&bytes);
            let bios = Bios {
                bytes,
                sha1,
                picked: true,
            };
            fits.push((version, path, bios));
        }
    }
    // The newest last, but for the one the library knows.
    fits.sort_by(|a, b| {
        let key = |f: &(String, PathBuf, Bios)| (Some(&f.2.sha1[..]) == learned, f.0.clone());
        key(a).cmp(&key(b)).then_with(|| b.1.cmp(&a.1))
    });
    let (version, path, bios) = fits
        .pop()
        .ok_or_else(|| needs(&format!("none in {} is one", dir.display())))?;
    let same = |f: &(String, PathBuf, Bios)| f.0 == version && f.2.sha1 != bios.sha1;
    if learned != Some(&bios.sha1[..])
        && let Some((_, other, _)) = fits.iter().find(|f| same(f))
    {
        return Err(format!(
            "both {} and {} could be the {}: give the file of one with --bios",
            path.display(),
            other.display(),
            needed.name
        ));
    }
    let version = match version.is_empty() {
        true => version,
        false => format!(", version {version}"),
    };
    eprintln!("BIOS: {}{version}", path.display());
    Ok(bios)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Folder;

    #[test]
    fn a_folder_is_one_game() {
        let dir = Folder::new("find");
        let find = |files: &[&str]| {
            let _ = std::fs::remove_dir_all(dir.path("game"));
            for file in files {
                dir.write(&format!("game/{file}"), "");
            }
            let found = find(&dir.arg("game"))?;
            assert_eq!(found.folder, dir.path("game"));
            let names = found.files.iter();
            let names: Vec<_> = names.map(|f| f.file_name().unwrap().to_owned()).collect();
            Ok::<_, String>((names, found.name))
        };
        let is = |files: &[&str], name: &str| {
            let files = files.iter().map(|f| f.into()).collect::<Vec<_>>();
            Ok((files, name.to_string()))
        };
        // The name's own dots are no extension.
        let mario = "Super Mario Bros. 3 (USA).nes";
        assert_eq!(
            find(&[mario, "notes.txt", "bios/a.gb"]),
            is(&[mario], "Super Mario Bros. 3 (USA)")
        );
        assert_eq!(find(&["a.BIN"]), is(&["a.BIN"], "a"));
        assert_eq!(find(&["a.bin", "a.cue"]), is(&["a.cue"], "a"));
        assert_eq!(
            find(&["b (Disc 1).cue", "a (Disc 2).cue", "Game.m3u"]),
            is(&["Game.m3u"], "Game")
        );
        let all: Vec<String> = (1..=11).map(|n| format!("G (Disc {n}) (v1).cue")).collect();
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        assert_eq!(find(&all), is(&all, "G (v1)"));
        for (files, why) in [
            (&["a.txt"][..], "no game"),
            (&["a.gb", "b.gb"], "several games"),
            (&["a (Disc 1).gb", "a (Disc 2).gb"], "several games"),
            (&["a (Disc 1).cue", "b (Disc 2).cue"], "several games"),
            (&["a (Disc 1).cue", "a (Disc 3).cue"], "disc 2 of"),
            (&["a (Disc 2).cue", "a (Disc 3).cue"], "disc 1 of"),
            (&["a (Disc 1).cue", "a (Disc 01).cue"], "are disc 1"),
        ] {
            let e = find(files).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn a_file_is_in_the_games_folder() {
        let dir = Folder::new("find-file");
        dir.write("G (Disc 1).cue", "");
        dir.write("other.gb", "");
        let found = find(&dir.arg("G (Disc 1).cue")).unwrap();
        assert_eq!(found.files, [dir.path("G (Disc 1).cue")]);
        assert_eq!(
            (&found.name[..], found.folder),
            ("G (Disc 1)", dir.path(""))
        );
        assert_eq!(find("Cargo.toml").unwrap().folder, Path::new("."));
        assert!(find(&dir.arg("none.gb")).is_err());
    }

    #[test]
    fn the_newest_bios_or_the_one_learned_with() {
        let dir = Folder::new("choose");
        let needed = Firmware {
            name: "test BIOS".into(),
            version: Box::new(|b| b.strip_prefix(b"v")?.first().map(|v| v.to_string())),
        };
        let game = Found {
            files: vec![],
            name: "Game".into(),
            folder: dir.path(""),
        };
        let choose = |given: Option<&str>, learned: Option<&str>| {
            let given = given.map(|g| dir.arg(g));
            let bios = choose(&needed, &game, given.as_deref(), learned)?;
            Ok::<_, String>(String::from_utf8(bios.bytes).unwrap())
        };
        assert!(choose(None, None).unwrap_err().contains("there is no "));
        assert!(choose(Some("bios"), None).is_err());
        dir.write("bios/x", "another console's");
        assert!(choose(None, None).unwrap_err().contains("none in "));
        for (file, text) in [("a", "v2"), ("b", "v3"), ("c", "v1"), ("d", "v3")] {
            dir.write(&format!("bios/{file}"), text);
        }
        assert_eq!(choose(None, None).as_deref(), Ok("v3"));
        let learned = sha1::hex_digest(b"v1");
        assert_eq!(choose(None, Some(&learned)).as_deref(), Ok("v1"));
        assert_eq!(choose(None, Some("gone")).as_deref(), Ok("v3"));
        assert_eq!(choose(Some("bios/a"), Some(&learned)).as_deref(), Ok("v2"));
        dir.write("bios/e", "v3 or so");
        assert!(choose(None, None).unwrap_err().contains("both "));
        // Whatever the file is.
        let given = choose(Some("bios/x"), None);
        assert_eq!(given.as_deref(), Ok("another console's"));
    }
}
