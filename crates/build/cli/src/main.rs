mod consoles;
mod labels;
mod learn;
mod library;
mod lock;
mod rom;
mod serve;

use hoist_discovery::Loc;
use hoist_toolchain::{Console, SavedPlay};
use rom::Rom;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
usage:
  hoist build --library <dir> --work <dir> [--bios <file>] -o <out.wasm> <rom>
      Build a game module from what the game's library folder has. The work
      folder, made if need be, is for the build's own files: keep it to
      build the game faster next time. Builds in one folder take turns.
  hoist learn --library <dir> [--bios <file>] [--delete] <rom> <misses dir>
      Merge the game's misses files, anywhere in a folder, into its
      library folder. Prints the files it used, one to a line, which are
      no longer needed; --delete deletes them.
  hoist add --library <dir> --labels <file> [--bios <file>] <rom>
      Merge the code locations of a hoist-labels file into the game's
      library folder.
  hoist info [--bios <file>] <rom>
      Identify a ROM.
  hoist serve [--port <n>] <dir>
      Serve the player in a folder (this repository's web/) at
      http://localhost:8064/, with the headers that let modules run on
      several threads.

A library folder is one game's: it holds code.labels and code.pages, and
is empty for a new game.

A PlayStation game is its disc's cue sheet (.cue) and needs the console's
BIOS (--bios). A game on several discs is every disc's cue sheet in
order, or an .m3u playlist listing them.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command: fn(&[String]) -> Result<ExitCode, String> = match args.first().map(String::as_str)
    {
        Some("build") => build,
        Some("learn") => learn::learn,
        Some("add") => add_cmd,
        Some("info") => info,
        Some("serve") => serve::serve,
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match command(&args[1..]) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

/// The repository this binary was built from, which has the module crate.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// Read a ROM, or a game a console reads itself (a disc's cue sheet, or
/// several discs'), with the firmware (BIOS) at `bios`.
fn read_rom(paths: &[String], bios: Option<&str>) -> Result<Rom, String> {
    let firmware = match bios {
        Some(b) => Some(std::fs::read(b).map_err(|e| format!("{b}: {e}"))?),
        None => None,
    };
    let as_paths: Vec<&Path> = paths.iter().map(Path::new).collect();
    for c in consoles::ALL {
        if let Some(r) = c.load(&as_paths, firmware.as_deref()) {
            let (bytes, data) = r?;
            return Ok(Rom::with_data(bytes, data));
        }
    }
    let [path] = paths else {
        return Err("give one ROM: only a game on several discs is several files".into());
    };
    Ok(Rom::new(
        std::fs::read(path).map_err(|e| format!("{path}: {e}"))?,
    ))
}

/// Take the option `name` and its value out of `args`.
fn option(args: &mut Vec<String>, name: &str) -> Result<Option<String>, String> {
    let Some(i) = args.iter().position(|a| a == name) else {
        return Ok(None);
    };
    if i + 1 == args.len() {
        return Err(format!("{name} needs a value"));
    }
    let value = args.remove(i + 1);
    args.remove(i);
    Ok(Some(value))
}

/// [`option`], for one that must be given.
fn needed(args: &mut Vec<String>, name: &str) -> Result<String, String> {
    option(args, name)?.ok_or_else(|| format!("missing {name}"))
}

/// The arguments that are not options: the ROM's path, or every disc's.
fn rom_args(args: Vec<String>) -> Result<Vec<String>, String> {
    if let Some(a) = args.iter().find(|a| a.starts_with('-')) {
        return Err(format!("unknown option {a}, or given twice"));
    }
    if args.is_empty() {
        return Err("missing ROM path".into());
    }
    Ok(args)
}

/// A new game's title: the ROM's file name, which for No-Intro
/// dumps is the game's full name, without a `(Disc 1)` tag. Header titles
/// are short internal names (`ZELDA NAYRU`) and stay in the labels' notes.
fn file_title(path: &str) -> Option<String> {
    let stem = Path::new(path).file_stem()?.to_string_lossy().into_owned();
    Some(without_disc_tag(&stem))
}

/// A name without its `(Disc N)` tag, as one disc of several is named.
fn without_disc_tag(name: &str) -> String {
    let Some(at) = name.find(" (Disc ") else {
        return name.to_string();
    };
    match name[at..].find(')') {
        Some(end) => format!("{}{}", &name[..at], &name[at + end + 1..]),
        None => name.to_string(),
    }
}

fn info(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let bios = option(&mut args, "--bios")?;
    let rom_paths = rom_args(args)?;
    let rom = read_rom(&rom_paths, bios.as_deref())?;
    println!("File      {}", rom_paths.join(", "));
    println!("Size      {} bytes", rom.data_len());
    println!("SHA-1     {}", rom.sha1());
    let Ok(console) = consoles::of(&rom) else {
        println!("Console   unknown");
        return Ok(ExitCode::from(1));
    };
    println!("Console   {}", console.name());
    let inspection = console.inspect(rom.bytes());
    for f in &inspection.header {
        println!("  {:<16} {}", f.label, f.value);
    }
    for p in &inspection.problems {
        println!("problem: {p}");
    }
    Ok(if inspection.problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// The library folder at `dir` for a ROM, and its console.
fn open(
    dir: &str,
    rom: &Rom,
    path: &str,
) -> Result<(library::Entry, &'static dyn Console), String> {
    let console = consoles::of(rom)?;
    let entry = library::Entry::open(Path::new(dir), rom, console, file_title(path))?;
    eprintln!("library: {} in {dir}", entry.meta.title);
    Ok((entry, console))
}

fn build(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let library = needed(&mut args, "--library")?;
    let work = needed(&mut args, "--work")?;
    let out = needed(&mut args, "-o")?;
    let bios = option(&mut args, "--bios")?;
    let rom_paths = rom_args(args)?;
    let rom_path = &rom_paths[0];
    let rom = read_rom(&rom_paths, bios.as_deref())?;
    let (entry, console) = open(&library, &rom, rom_path)?;

    // Builds in different folders run at the same time.
    let work = std::path::absolute(&work).map_err(|e| format!("{work}: {e}"))?;
    let _lock = lock::dir(&work, || {
        eprintln!("waiting for another build in this folder to finish");
    })?;
    let cargo_dir = work.join("hoist-build");
    let gen_dir = work.join("hoist-gen");
    if gen_dir.exists() {
        std::fs::remove_dir_all(&gen_dir).map_err(|e| format!("{}: {e}", gen_dir.display()))?;
    }
    generate_program(console, rom.bytes(), &entry, &gen_dir)?;
    hoist_toolchain::write_runtime(console, &gen_dir)?;
    // What the module embeds: the ROM, or what the console says (a disc's
    // boot pack, without the sectors the host supplies).
    let rom_abs = match console.embedded(rom.bytes()) {
        Some(bytes) => {
            let path = gen_dir.join("embedded.bin");
            std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
            std::fs::canonicalize(&path).map_err(|e| format!("{}: {e}", path.display()))?
        }
        None => std::fs::canonicalize(rom_path).map_err(|e| format!("{rom_path}: {e}"))?,
    };
    let status =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .current_dir(repo_root())
            .args([
                "build",
                "--release",
                "--target",
                "wasm32-wasip1-threads",
                "-p",
                "hoist-module",
                "--features",
                console.id(),
                "--target-dir",
            ])
            .arg(&cargo_dir)
            .env("HOIST_ROM", &rom_abs)
            .env("HOIST_TITLE", &entry.meta.title)
            .env("HOIST_SHA1", rom.sha1())
            .env("HOIST_GEN", &gen_dir)
            .status()
            .map_err(|e| format!("running cargo: {e}"))?;
    if !status.success() {
        return Err("cargo build failed".into());
    }
    let built = cargo_dir.join("wasm32-wasip1-threads/release/hoist_module.wasm");
    std::fs::copy(&built, &out).map_err(|e| format!("copying {}: {e}", built.display()))?;
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    eprintln!("wrote {out} ({size} bytes)");
    eprintln!("note: the module contains the game; do not share or commit it");
    Ok(ExitCode::SUCCESS)
}

/// Discover, check and generate the program.
fn generate_program(
    console: &dyn Console,
    bytes: &[u8],
    entry: &library::Entry,
    dir: &Path,
) -> Result<(), String> {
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
        ran: &learn::ran_in(&pages),
        pages: &pages,
    };
    let plan = hoist_toolchain::plan(console, bytes, symbols, learned, &play)?;
    eprintln!(
        "discovery: {} instructions; play ran {} ({:.1}s)",
        plan.map.insts.len(),
        plan.traced,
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
    Ok(())
}

fn add_cmd(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let library = needed(&mut args, "--library")?;
    let file = needed(&mut args, "--labels")?;
    let bios = option(&mut args, "--bios")?;
    let rom_paths = rom_args(args)?;
    let rom = read_rom(&rom_paths, bios.as_deref())?;
    let (entry, console) = open(&library, &rom, &rom_paths[0])?;
    let new = entry.add_code(&read_code_labels(&file, &rom, console)?, false)?;
    eprintln!("library: {new} code labels imported from {file}");
    Ok(ExitCode::SUCCESS)
}

/// Code locations from a hoist-labels file, which must be for this ROM.
fn read_code_labels(path: &str, rom: &Rom, console: &dyn Console) -> Result<Vec<Loc>, String> {
    let err = |e: &dyn std::fmt::Display| format!("{path}: {e}");
    let text = std::fs::read_to_string(path).map_err(|e| err(&e))?;
    let f = labels::parse(&text).map_err(|e| err(&e))?;
    if f.platform.as_deref().is_some_and(|p| p != console.id()) {
        return Err(err(&"labels for another console"));
    }
    if f.game.as_ref().is_some_and(|g| !rom.is(&g.sha1, None)) {
        return Err(err(&"labels for another ROM"));
    }
    Ok(f.labels.iter().map(|l| l.loc).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_taken_out() {
        let mut args: Vec<String> = ["--work", "w", "rom", "-o"].map(String::from).into();
        assert_eq!(needed(&mut args, "--work").as_deref(), Ok("w"));
        assert!(needed(&mut args, "--library").is_err());
        assert!(option(&mut args, "-o").is_err());
        assert_eq!(option(&mut args, "--bios"), Ok(None));
        assert_eq!(args, ["rom", "-o"]);
        assert!(rom_args(args).is_err());
    }

    #[test]
    fn titles_drop_the_disc() {
        assert_eq!(
            file_title("roms/Metal Gear Solid (Europe) (Disc 1).cue").as_deref(),
            Some("Metal Gear Solid (Europe)")
        );
        assert_eq!(
            file_title("Final Fantasy VII (USA) (Disc 2) (Rev 1).cue").as_deref(),
            Some("Final Fantasy VII (USA) (Rev 1)")
        );
        assert_eq!(
            file_title("Rayman (USA).cue").as_deref(),
            Some("Rayman (USA)")
        );
    }
}
