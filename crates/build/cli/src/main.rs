mod consoles;
mod labels;
mod library;
mod rom;
mod serve;

use hoist_core::files::{self, CodePage, MISSES_FORMAT, RECORDING_FORMAT, Recording};
use hoist_discovery::Loc;
use hoist_toolchain::{Console, ReplayCache};
use hoist_util::json;
use rom::Rom;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
usage:
  hoist build [--bios <file>] -o <out.wasm> <rom>
      Build a game module, learning from recordings/<console>/<library id>/.
  hoist add [--bios <file>] [--labels <file>] <rom>
      Add a ROM to the library, merging in the code locations of a
      hoist-labels file.
  hoist info [--bios <file>] <rom>
      Identify a ROM and check it against the library.
  hoist serve [--port <n>] [<dir>]
      Serve the player (web/, or <dir>) at http://localhost:8064/, with
      the headers that let modules run on several threads.

A PlayStation game is its disc's cue sheet (.cue) and needs the console's
BIOS (--bios). A game on several discs is every disc's cue sheet in
order, or an .m3u playlist listing them.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command: fn(&[String]) -> Result<ExitCode, String> = match args.first().map(String::as_str)
    {
        Some("build") => build,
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

/// The repository this binary was built from: the library, recordings and
/// the module crate live here.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// Cargo's target directory: `CARGO_TARGET_DIR`, or the repository's `target/`.
fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"))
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

/// Take `--bios <file>` out of `args`.
fn bios_arg(args: &[String]) -> Result<(Option<String>, Vec<String>), String> {
    let mut bios = None;
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--bios" {
            bios = Some(it.next().ok_or("--bios needs a file")?.clone());
        } else {
            rest.push(a.clone());
        }
    }
    Ok((bios, rest))
}

/// The arguments that are not options: the ROM's path, or every disc's.
fn rom_args(rest: impl Iterator<Item = String>) -> Result<Vec<String>, String> {
    let mut roms = Vec::new();
    for a in rest {
        if a.starts_with('-') {
            return Err(format!("unknown option {a}"));
        }
        roms.push(a);
    }
    if roms.is_empty() {
        return Err("missing ROM path".into());
    }
    Ok(roms)
}

/// A new library entry's title: the ROM's file name, which for No-Intro
/// dumps is the game's full name, without a `(Disc 1)` tag. Header titles
/// are short internal names (`ZELDA NAYRU`) and stay in the entry's notes.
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
    let (bios, args) = bios_arg(args)?;
    let rom_paths = rom_args(args.iter().cloned())?;
    let rom = read_rom(&rom_paths, bios.as_deref())?;
    let entry = library::find(&rom)?;
    println!("File      {}", rom_paths.join(", "));
    println!("Size      {} bytes", rom.data_len());
    println!("SHA-1     {}", rom.sha1());
    let Ok(console) = consoles::of(&rom, entry.as_ref()) else {
        println!("Console   unknown");
        return Ok(ExitCode::from(1));
    };
    println!("Console   {}", console.name());
    match &entry {
        Some(e) => println!("Library   {} ({})", e.meta.title, e.meta.id),
        None => println!("Library   not in the library (hoist add)"),
    }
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

fn build(args: &[String]) -> Result<ExitCode, String> {
    let (bios, args) = bios_arg(args)?;
    let mut out = None;
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" | "--out" => out = Some(it.next().ok_or("-o needs a path")?.clone()),
            _ => rest.push(a.clone()),
        }
    }
    let rom_paths = rom_args(rest.into_iter())?;
    let rom_path = &rom_paths[0];
    let out = out.ok_or("missing -o <out.wasm>")?;
    let rom = read_rom(&rom_paths, bios.as_deref())?;
    let found = library::find(&rom)?;
    let console = consoles::of(&rom, found.as_ref())?;
    let entry = match found {
        Some(e) => e,
        None => {
            let e = library::add(&rom, console, None, file_title(rom_path))?;
            eprintln!("library: added this ROM as {}", e.dir.display());
            e
        }
    };
    eprintln!("library: {} ({})", entry.meta.title, entry.meta.id);

    let root = repo_root();
    let target = target_dir();
    let gen_dir = target.join("hoist-gen").join(&entry.meta.id);
    if gen_dir.exists() {
        std::fs::remove_dir_all(&gen_dir).map_err(|e| format!("{}: {e}", gen_dir.display()))?;
    }
    let play = load_play(&entry, console)?;
    let cache = replay_cache(&rom, &entry, &play)?;
    generate_program(console, rom.bytes(), &entry, &play, &cache, &gen_dir)?;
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
            .current_dir(&root)
            .args([
                "build",
                "--release",
                "--target",
                "wasm32-wasip1-threads",
                "-p",
                "hoist-module",
                "--features",
                console.id(),
            ])
            .env("HOIST_ROM", &rom_abs)
            .env("HOIST_TITLE", &entry.meta.title)
            .env("HOIST_GEN", &gen_dir)
            .status()
            .map_err(|e| format!("running cargo: {e}"))?;
    if !status.success() {
        return Err("cargo build failed".into());
    }
    let built = target.join("wasm32-wasip1-threads/release/hoist_module.wasm");
    std::fs::copy(&built, &out).map_err(|e| format!("copying {}: {e}", built.display()))?;
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    eprintln!("wrote {out} ({size} bytes)");
    eprintln!("note: the module contains the game; do not share or commit it");
    Ok(ExitCode::SUCCESS)
}

/// Where replays are kept between builds ([`ReplayCache`]), each keyed by
/// what it depends on: the recording, the whole image (a BIOS included) and
/// this build tool, whose interpreter replays it. Any change to the tool
/// replays everything again.
fn replay_cache(
    rom: &Rom,
    entry: &library::Entry,
    play: &SavedPlay,
) -> Result<ReplayCache, String> {
    let dir = target_dir().join("hoist-replays").join(&entry.meta.id);
    if play.recording_digests.is_empty() {
        return Ok(ReplayCache::new(dir, Vec::new()));
    }
    let exe = std::env::current_exe()
        .and_then(std::fs::read)
        .map_err(|e| format!("reading the build tool: {e}"))?;
    let salt = hoist_util::sha1::hex_digest(&exe) + &rom.identity();
    let keys = play
        .recording_digests
        .iter()
        .map(|d| hoist_util::sha1::hex_digest(format!("{salt}{d}").as_bytes()))
        .collect();
    Ok(ReplayCache::new(dir, keys))
}

/// Discover, check and generate the program.
fn generate_program(
    console: &dyn Console,
    bytes: &[u8],
    entry: &library::Entry,
    play: &SavedPlay,
    cache: &ReplayCache,
    dir: &Path,
) -> Result<(), String> {
    let (symbols, learned) = entry.code()?;
    eprintln!(
        "library: {} imported code labels, {} learned from play",
        symbols.len(),
        learned.len()
    );
    let t = std::time::Instant::now();
    let plan = hoist_toolchain::plan(
        console,
        bytes,
        symbols,
        learned,
        &hoist_toolchain::SavedPlay {
            recordings: &play.recordings,
            cache,
            ran: &play.ran,
            pages: &play.pages,
        },
    )?;
    for ((path, &n), &cached) in play
        .recording_paths
        .iter()
        .zip(&plan.replay_only)
        .zip(&plan.cached)
    {
        if cached {
            eprintln!(
                "recording: {} replay kept from an earlier build",
                path.display()
            );
        }
        if n == 0 {
            eprintln!(
                "recording: {} adds nothing the labels do not: it can be deleted",
                path.display()
            );
        } else {
            eprintln!(
                "recording: {} still needed: it ran {n} instructions in RAM that only a replay brings back",
                path.display()
            );
        }
    }
    for (i, why) in &plan.stopped {
        eprintln!(
            "recording: {} stopped at {why}",
            play.recording_paths[*i].display()
        );
    }
    if plan.learned_new > 0 {
        let new = entry.add_code(&plan.learned, true)?;
        eprintln!(
            "library: {new} new code locations from play saved to {}",
            entry.labels_path().display()
        );
    }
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
    for r in &plan.ram {
        eprintln!("ram code: {:04x}, {} bytes", r.addr, r.bytes.len());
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

/// What the test host saved about play: recordings to replay (and their
/// files), and the instructions modules ran through their interpreter, with
/// the pages of RAM they ran from (misses files).
struct SavedPlay {
    recordings: Vec<Recording>,
    recording_paths: Vec<PathBuf>,
    /// SHA-1 of each recording's file, which names its kept replay.
    recording_digests: Vec<String>,
    ran: Vec<Loc>,
    pages: Vec<CodePage>,
}

/// Every `.json` in `recordings/<console>/<library id>/`: recordings and
/// misses files from the test host, each checked to be for this game.
fn load_play(entry: &library::Entry, console: &dyn Console) -> Result<SavedPlay, String> {
    let dir = repo_root()
        .join("recordings")
        .join(&entry.meta.console)
        .join(&entry.meta.id);
    let mut paths: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(files) => files
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect(),
        Err(_) => Vec::new(),
    };
    paths.sort();
    let mut play = SavedPlay {
        recordings: Vec::new(),
        recording_paths: Vec::new(),
        recording_digests: Vec::new(),
        ran: Vec::new(),
        pages: Vec::new(),
    };
    for p in paths {
        let err = |e: &dyn std::fmt::Display| format!("{}: {e}", p.display());
        let text = std::fs::read_to_string(&p).map_err(|e| err(&e))?;
        let doc = json::parse(&text).map_err(|e| err(&e))?;
        let (from_console, title) = files::game_of(&doc);
        if from_console != console.id() || title != entry.meta.title {
            return Err(err(&format!(
                "from {title} ({from_console}), not {} ({})",
                entry.meta.title,
                console.id()
            )));
        }
        match files::format_of(&doc) {
            RECORDING_FORMAT => {
                play.recordings
                    .push(Recording::from_json(&doc).map_err(|e| err(&e))?);
                play.recording_paths.push(p.clone());
                play.recording_digests
                    .push(hoist_util::sha1::hex_digest(text.as_bytes()));
                eprintln!("recording: {}", p.display());
            }
            MISSES_FORMAT => {
                // What a module ran through its interpreter fallback.
                let locations = files::read_misses(&doc).map_err(|e| err(&e))?;
                let pages = files::read_miss_pages(&doc).map_err(|e| err(&e))?;
                eprintln!(
                    "misses: {} ({} instructions, {} pages of RAM code)",
                    p.display(),
                    locations.len(),
                    pages.len()
                );
                play.ran.extend(locations);
                play.pages.extend(pages);
            }
            other => return Err(err(&format!("unknown format {other:?}"))),
        }
    }
    Ok(play)
}

fn add_cmd(args: &[String]) -> Result<ExitCode, String> {
    let (bios, args) = bios_arg(args)?;
    let args = &args[..];
    let mut labels_file = None;
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--labels" => labels_file = Some(it.next().ok_or("--labels needs a file")?.clone()),
            _ => rest.push(a.clone()),
        }
    }
    let rom_paths = rom_args(rest.into_iter())?;
    let rom = read_rom(&rom_paths, bios.as_deref())?;
    let existing = library::find(&rom)?;
    let console = consoles::of(&rom, existing.as_ref())?;
    let entry = library::add(&rom, console, existing, file_title(&rom_paths[0]))?;
    eprintln!("library: {} ({})", entry.meta.title, entry.dir.display());
    if let Some(f) = labels_file {
        let new = entry.add_code(&read_code_labels(&f, &rom, console)?, false)?;
        eprintln!("library: {new} code labels imported from {f}");
    }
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
