//! `hoist map`: merge recordings of a game's disc reads into its disc map
//! ([`hoist_disc::map`]), which players load ahead by.

use crate::{flag, learn, library, lock, rom_arg};
use hoist_disc::Index;
use hoist_disc::map::{Added, Map};
use hoist_util::json::Value;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Most bytes of a recording that is read.
const MAX_FILE: u64 = 64 << 20;

pub fn map(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let delete = flag(&mut args, "--delete");
    let json = flag(&mut args, "--json");
    let dir = args
        .pop()
        .ok_or("missing the packed game's index and the folder of recordings")?;
    let index_path = PathBuf::from(rom_arg(args)?);
    let named = |path: &Path, e: String| format!("{}: {e}", path.display());
    let index = std::fs::read(&index_path).map_err(|e| named(&index_path, e.to_string()))?;
    let index = Index::read(&index).map_err(|e| named(&index_path, e))?;
    let found = learn::json_files(Path::new(&dir))?;

    let folder = index_path.parent().filter(|d| !d.as_os_str().is_empty());
    let _lock = lock::dir(folder.unwrap_or(Path::new(".")), || {
        eprintln!("waiting for another hoist command in this folder");
    })?;
    let path = index_path.with_extension("discmap");
    let mut map = match std::fs::read_to_string(&path) {
        Ok(text) => Map::read(&text, &index).map_err(|e| named(&path, e))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(&index),
        Err(e) => return Err(named(&path, e.to_string())),
    };
    let (mut used, mut refused) = (Vec::new(), Vec::new());
    let (mut new, mut others) = (0u32, 0u32);
    for file in found {
        let added = read(&file).and_then(|text| map.add(&text, &index));
        match added {
            Ok(Added::Other) => others += 1,
            Ok(added) => {
                new += (added == Added::Yes) as u32;
                used.push(file);
            }
            Err(e) => {
                eprintln!("refused: {}", named(&file, e.clone()));
                refused.push(Value::object([
                    ("file", Value::from(file.display().to_string())),
                    ("error", e.into()),
                ]));
            }
        }
    }
    if new > 0 {
        library::replace(&path, &map.write()).map_err(|e| named(&path, e.to_string()))?;
        eprintln!("wrote {}", path.display());
    }
    eprintln!(
        "map: {new} new recordings, {} in all, of {} parts of the discs",
        map.sessions(),
        map.blocks()
    );
    eprintln!(
        "recordings: {} files used, {} refused, {others} not this game's",
        used.len(),
        refused.len()
    );
    // Only now that the map has what they say.
    for file in &used {
        if delete {
            std::fs::remove_file(file).map_err(|e| named(file, e.to_string()))?;
        }
        if !json {
            println!("{}", file.display());
        }
    }
    let code = ExitCode::from(!refused.is_empty() as u8);
    if json {
        let used: Vec<String> = used.iter().map(|p| p.display().to_string()).collect();
        let done = Value::object([
            ("ok", true.into()),
            ("hoist", hoist_core::VERSION.into()),
            ("console", index.console.into()),
            ("sha1", index.sha1.into()),
            ("map", path.display().to_string().into()),
            ("changed", (new > 0).into()),
            ("recordings", (map.sessions() as u32).into()),
            ("used", used.into()),
            ("deleted", delete.into()),
            ("refused", Value::Array(refused)),
            ("others", others.into()),
        ]);
        println!("{done}");
    }
    Ok(code)
}

fn read(path: &Path) -> Result<String, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_FILE {
        return Err(format!("{size} bytes is too large for a recording"));
    }
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_disc::{Disc, Game};

    #[test]
    fn recordings_go_in_the_map_once() {
        let dir = std::env::temp_dir().join(format!("hoist-map-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("reads")).unwrap();
        let disc = Disc {
            sector_size: 2048,
            files: vec![],
            image: vec![0; 200 * 2048],
            chunk: 64,
            about: Value::Null,
        };
        let game = Game {
            console: "ps1",
            name: "Game",
            discs: &[disc],
        };
        let index = game.pack(|_, _| Ok(())).unwrap();
        std::fs::write(dir.join("Game (USA).index"), &index).unwrap();
        let write = |name: &str, sha1: &str, runs: &str| {
            let text = format!(r#"{{"format":"hoist-reads-1","sha1":"{sha1}","runs":{runs}}}"#);
            std::fs::write(dir.join("reads").join(name), text).unwrap();
        };
        let there = |name: &str| dir.join("reads").join(name).exists();
        let arg = |name: &str| dir.join(name).display().to_string();
        let map_path = dir.join("Game (USA).discmap");
        let run = |more: &[&str]| {
            let mut args = vec![arg("Game (USA).index"), arg("reads")];
            args.extend(more.iter().map(|a| a.to_string()));
            map(&args).unwrap()
        };
        write("other.json", "ff", "[]");
        let _ = run(&[]);
        assert!(!map_path.exists());
        write("a.json", &game.sha1(), "[[1,0,0,16],[2,0,128,16]]");
        let _ = run(&[]);
        let once = std::fs::read_to_string(&map_path).unwrap();
        assert!(once.contains(r#"[0,0,[[0,2,1]]]"#), "{once}");
        // Again: it is in already, and can go.
        write("bad.json", &game.sha1(), "[[1,0,0,900]]");
        assert_eq!(run(&["--delete"]), ExitCode::from(1));
        assert_eq!(std::fs::read_to_string(&map_path).unwrap(), once);
        assert!(!there("a.json") && there("bad.json") && there("other.json"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
