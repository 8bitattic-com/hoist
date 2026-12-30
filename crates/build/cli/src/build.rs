//! `hoist build`: everything from a game's folder to what players load.

use crate::gather::{self, Gathered};
use crate::library::{self, Entry};
use crate::publish::Publish;
use crate::{at, compile, consoles, flag, game, game_arg, lock, option};
use hoist_disc::Game;
use hoist_toolchain::{Console, Generated, SavedPlay};
use hoist_util::json::Value;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The folder for a build's own files.
struct Work {
    dir: PathBuf,
    /// Made for this build, and deleted after it.
    temporary: bool,
    _lock: Option<std::fs::File>,
}

impl Work {
    /// The caller's folder, which is kept. Builds in different folders run
    /// at the same time.
    fn kept(dir: &str) -> Result<Work, String> {
        let dir = std::path::absolute(dir).map_err(at(dir))?;
        let lock = lock::dir(&dir, || {
            eprintln!("waiting for another build in this folder to finish");
        })?;
        Ok(Work {
            dir,
            temporary: false,
            _lock: Some(lock),
        })
    }

    /// A new folder that only this user can read, as it has the game in it.
    fn temporary() -> Result<Work, String> {
        let temp = std::path::absolute(std::env::temp_dir()).map_err(|e| e.to_string())?;
        // A build that was killed leaves its folder, and process ids return.
        for n in 0.. {
            let dir = temp.join(format!("hoist-{}-{n}", std::process::id()));
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {
                    return Ok(Work {
                        dir,
                        temporary: true,
                        _lock: None,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(at(&dir)(e)),
            }
        }
        unreachable!()
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if self.temporary
            && let Err(e) = std::fs::remove_dir_all(&self.dir)
        {
            eprintln!("warning: {} not deleted: {e}", self.dir.display());
        }
    }
}

pub fn build(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let bios = option(&mut args, "--bios")?;
    let misses = option(&mut args, "--misses")?;
    let library = option(&mut args, "--library")?;
    let out = option(&mut args, "--out")?;
    let work = option(&mut args, "--work")?;
    let delete = flag(&mut args, "--delete");
    let optimise = flag(&mut args, "--optimise");
    let json = flag(&mut args, "--json");
    let found = game::find(&game_arg(args)?)?;
    let folder = |given: Option<String>, name: &str| {
        given.map_or_else(|| found.folder.join(name), PathBuf::from)
    };
    let misses = match misses {
        Some(dir) => Some(PathBuf::from(dir)),
        None => {
            let own = folder(None, "misses");
            library::is_there(&own)?.then_some(own)
        }
    };
    let library = folder(library, "library").join(&found.name);
    in_its_folder(&library, &found)?;
    let out = folder(out, "publish");

    // What fails soonest goes first.
    let known = !library::files_at(&library)?.is_empty();
    let learned_with = library::bios_at(&library)?;
    let (rom, bios) = game::read(&found, bios.as_deref(), learned_with.as_deref())?;
    let console = consoles::of(&rom)?;
    console.ready(&found.files, rom.bytes())?;
    if known && learned_with.is_none() && bios.as_ref().is_some_and(|b| b.picked) {
        eprintln!(
            "warning: the library doesn't say which BIOS it was learned with: if it wasn't this one, give its file with --bios, once"
        );
    }
    let bios = bios.as_ref().map(|b| &b.sha1[..]);
    let entry = Entry::open(&library, &rom, bios, console)?;
    if known && learned_with.as_deref() != bios {
        // Later builds then pick this one.
        entry.add_code(&[], true)?;
    }
    let title = &entry.meta.title;
    eprintln!("game: {title}, for the {}", console.name());
    let sha1 = rom.sha1().to_string();
    let discs = console.discs(rom.bytes())?;
    let game = Game {
        console: console.id(),
        name: &found.name,
        sha1: &sha1,
        discs: &discs,
    };
    let gathered = match misses {
        Some(dir) => gather::gather(&dir, &entry, console, rom.bytes(), &game)?,
        None => Gathered::default(),
    };

    let work = match work {
        Some(dir) => Work::kept(&dir)?,
        None => Work::temporary()?,
    };
    let gen_dir = work.dir.join("hoist-gen");
    if gen_dir.exists() {
        std::fs::remove_dir_all(&gen_dir).map_err(at(&gen_dir))?;
    }
    let program = generate_program(console, rom.bytes(), &entry, &gen_dir)?;
    // Not errors: hacks and homebrew games leave odd headers.
    let problems = console.inspect(rom.bytes()).problems;
    for p in &problems {
        eprintln!("warning: {p}");
    }
    hoist_toolchain::write_runtime(console, &gen_dir)?;

    let publish = Publish::open(&out, &found.name)?;
    let (packed, map) = if discs.is_empty() {
        (None, None)
    } else {
        let map = entry.map(&game)?;
        eprintln!("disc map: what follows {} parts of the discs", map.blocks());
        let map = (!map.is_empty()).then(|| map.write());
        (Some(publish.discs(&game)?), map)
    };
    let embedded = match console.embedded(rom.bytes()) {
        Some(embedded) => embedded,
        None => rom.bytes().to_vec(),
    };
    // A disc's image is large, and so is what the compiler needs.
    drop(discs);
    drop(rom);
    let built = work.dir.join("hoist_module.wasm");
    compile::Compiler::new(&[console])?.compile(
        console,
        compile::Game {
            title,
            sha1: &sha1,
            rom: embedded,
        },
        (&gen_dir, &program),
        &work.dir,
        &built,
        optimise,
    )?;
    let wasm = std::fs::read(&built).map_err(at(&built))?;
    let files = publish.finish(wasm, packed, map.as_deref())?;
    for (path, size) in &files {
        eprintln!("published {} ({size} bytes)", path.display());
    }
    eprintln!("note: these files contain the game; do not share or commit them");
    // Only now that all that they say is in use.
    let deleted = if delete {
        gathered.delete()
    } else {
        Vec::new()
    };
    if json {
        let done = [
            ("module", shown(&files[0].0)),
            ("bytes", Value::Number(files[0].1 as f64)),
            ("instructions", program.instructions.into()),
            ("optimised", optimise.into()),
            ("files", sizes(&files)),
            (
                "problems",
                Value::Array(problems.into_iter().map(Value::from).collect()),
            ),
        ];
        let learned = learned(&gathered, &deleted);
        println!("{}", report(&entry, done.into_iter().chain(learned)));
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether the library at `library` is where it should be: not beside the
/// game, where earlier versions of hoist kept it, and which would be taken
/// for a game without one.
fn in_its_folder(library: &Path, game: &game::Found) -> Result<(), String> {
    if !library::files_at(library)?.is_empty() {
        return Ok(());
    }
    let beside = library::files_at(&game.folder.join(&game.name))?;
    if beside.is_empty() {
        return Ok(());
    }
    let names: Vec<_> = beside
        .iter()
        .filter_map(|f| Some(f.file_name()?.to_string_lossy()))
        .collect();
    let folder = library.parent().unwrap_or(library);
    Err(format!(
        "the game's library is beside it, and its place is {}: move {} there",
        folder.display(),
        names.join(", ")
    ))
}

fn shown(path: &Path) -> Value {
    path.display().to_string().into()
}

fn sizes(files: &[(PathBuf, u64)]) -> Value {
    let each = files.iter().map(|(path, size)| {
        Value::object([
            ("file", shown(path)),
            ("bytes", Value::Number(*size as f64)),
        ])
    });
    Value::Array(each.collect())
}

/// What a build did, for `--json`.
fn report(entry: &Entry, more: impl Iterator<Item = (&'static str, Value)>) -> Value {
    let game = &entry.meta;
    let every = [
        ("ok", true.into()),
        ("hoist", hoist_core::VERSION.into()),
        ("console", game.console.as_str().into()),
        ("title", game.title.as_str().into()),
        ("sha1", game.sha1.as_str().into()),
    ];
    Value::object(every.into_iter().chain(more))
}

/// What came of the misses, for `--json`.
fn learned(gathered: &Gathered, deleted: &[&Path]) -> [(&'static str, Value); 10] {
    let refused = gathered
        .refused
        .iter()
        .map(|(path, e)| Value::object([("file", shown(path)), ("error", e.as_str().into())]));
    let used = gathered.used.iter().map(|p| shown(p));
    let deleted = deleted.iter().map(|p| shown(p));
    [
        ("changed", gathered.changed().into()),
        ("new_labels", gathered.labels.into()),
        ("new_pages", gathered.pages.into()),
        ("new_instructions", gathered.instructions.into()),
        ("pages_left_out", gathered.left_out.into()),
        ("new_disc_map", gathered.map.into()),
        ("used", Value::Array(used.collect())),
        ("deleted", Value::Array(deleted.collect())),
        ("refused", Value::Array(refused.collect())),
        ("others", gathered.others.into()),
    ]
}

/// Discover, check and generate the program. Returns how many instructions
/// it compiles.
fn generate_program(
    console: &dyn Console,
    bytes: &[u8],
    entry: &Entry,
    dir: &Path,
) -> Result<Generated, String> {
    let (symbols, learned) = entry.code()?;
    let pages = entry.pages()?;
    eprintln!(
        "library: {} imported code labels, {} learned from play, {} pages of RAM code",
        symbols.len(),
        learned.len(),
        pages.len()
    );
    let t = std::time::Instant::now();
    let play = SavedPlay {
        ran: &gather::ran_in(&pages),
        pages: &pages,
    };
    let plan = hoist_toolchain::plan(console, bytes, symbols, learned, &play)?;
    eprintln!(
        "discovery: {} instructions; play ran {} ({:.1}s)",
        plan.map.insts.len(),
        plan.played,
        t.elapsed().as_secs_f64()
    );
    if !plan.missing.is_empty() {
        // The module runs code that was not compiled through its
        // interpreter, so this costs speed there, not correctness.
        eprintln!(
            "warning: play ran {} instructions that discovery did not find; the module runs them through its interpreter: {}",
            plan.missing.len(),
            plan.missing
                .iter()
                .take(20)
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    let g = console.generate(bytes, &plan, dir)?;
    eprintln!(
        "generated: {} instructions in {} regions over {} banks, {} lines of Rust in {}",
        g.instructions,
        g.regions,
        g.banks,
        g.lines,
        dir.display()
    );
    Ok(g)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::info;
    use crate::tests::Folder;

    /// A game that needs a BIOS says so before its discs are read, or its
    /// misses looked at: here neither can be.
    #[test]
    fn a_missing_bios_is_said_at_once() {
        let folder = Folder::new("no-bios");
        let disc = |bin: &str| format!("FILE \"{bin}\" BINARY\nTRACK 01 MODE1/2048\n");
        let mut licence = vec![0; 5 * 2352];
        licence[4 * 2352 + 100..][..6].copy_from_slice(b"Europe");
        folder.write("disc/a.bin", &licence);
        folder.write("disc/a.cue", disc("a.bin"));
        folder.write("discs/b (Disc 1).bin", &licence);
        folder.write("discs/b (Disc 1).cue", disc("b (Disc 1).bin"));
        folder.write("discs/b (Disc 2).cue", disc("none.bin"));
        let mut advance = vec![0; 0xC0];
        advance[4..8].copy_from_slice(&[0x24, 0xFF, 0xAE, 0x51]);
        advance[0xB2] = 0x96;
        folder.write("advance/game.gba", advance);
        for (game, bios) in [
            ("disc", "European PlayStation BIOS"),
            ("discs", "European PlayStation BIOS"),
            ("advance", "Game Boy Advance BIOS"),
        ] {
            let game = folder.arg(game);
            let misses = ["--misses".to_string(), folder.arg("none")];
            let needs = format!("needs a {bios}, and there is no {game}/bios");
            let args = [std::slice::from_ref(&game), &misses].concat();
            for result in [build(&args), info(&[game])] {
                let e = result.unwrap_err();
                assert!(e.contains(&needs), "{e}");
            }
        }
    }

    #[test]
    fn a_library_beside_its_game_is_to_be_moved() {
        let folder = Folder::new("beside");
        folder.write("Game.nes", "");
        folder.write("Game.labels", "");
        let game = folder.arg("");
        let e = build(std::slice::from_ref(&game)).unwrap_err();
        assert!(e.contains("move Game.labels there"), "{e}");
        // Unless it is said to be there, or there is a newer one.
        let there = build(&["--library".into(), game.clone(), game.clone()]);
        assert!(there.unwrap_err().contains("not a labels file"));
        folder.write("library/Game.labels", "# hoist-labels 9\n");
        assert!(build(&[game]).unwrap_err().contains("unsupported version"));
        assert!(!folder.path("publish").exists());
    }

    #[test]
    fn a_temporary_folder_goes_after_the_build() {
        let (a, b) = (Work::temporary().unwrap(), Work::temporary().unwrap());
        assert_ne!(a.dir, b.dir);
        let dir = a.dir.clone();
        std::fs::write(dir.join("file"), "").unwrap();
        drop(a);
        assert!(!dir.exists() && b.dir.exists());

        let kept = b.dir.join("kept");
        drop(Work::kept(kept.to_str().unwrap()).unwrap());
        assert!(kept.exists());
    }
}
