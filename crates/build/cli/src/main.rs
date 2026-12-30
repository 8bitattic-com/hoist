mod compile;
mod consoles;
mod labels;
mod learn;
mod library;
mod lock;
mod map;
mod pack;
mod rom;
mod serve;

use hoist_discovery::Loc;
use hoist_toolchain::{Console, Generated, SavedPlay};
use hoist_util::json::Value;
use rom::Rom;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
usage:
  hoist build [--bios <file>] [--work <dir>] [-o <out.wasm>] [--optimise]
              [--json] <rom>
      Build a game module from the ROM and its library. The build's own
      files, such as the Rust it generates, go in a temporary folder, or
      in --work, which is made if need be and kept. Builds in one folder
      take turns. --optimise makes a faster module, and takes about
      three times as long, and more memory.
  hoist learn [--bios <file>] [--delete] [--json] <rom> <misses dir>
      Merge the game's misses files, anywhere in a folder, into its
      library. Prints the files it used, one to a line, which are no
      longer needed; --delete deletes them.
  hoist add --labels <file> [--bios <file>] <rom>
      Merge the code locations of a hoist-labels file into the game's
      library.
  hoist info [--bios <file>] <rom>
      Identify a ROM.
  hoist pack [-o <dir>] [--json] <game.cue or .m3u>
      Pack a game's discs in hoist's own format, which players load in
      pieces: Game.index, and Game.disc1 and on, beside the cue sheet or
      in a folder.
  hoist unpack [-o <dir>] <game.index>
      Write the files of a packed game's discs back, exactly as they were.
      Their cue sheets are not in it.
  hoist map [--delete] [--json] <game.index> <recordings dir>
      Merge recordings of what a packed game read of its discs, anywhere in
      a folder, into Game.discmap, which players load ahead by. Prints the
      files it used, which are no longer needed; --delete deletes them.
  hoist serve [--port <n>] [--games <dir>] [--delay <ms>] [--speed <Mbit/s>]
              <dir>
      Serve the player in a folder (this repository's web/) at
      http://localhost:8064/, with the headers that let modules run on
      several threads. --games lists the modules in a folder, and the
      folders in it, in the player, which loads their packed discs in
      pieces. --delay and --speed load discs as a slower connection would.
  hoist bundle <dir>
      Make a folder with hoist (bin/hoist) and all it needs, for computers
      without Rust. Only from hoist's repository.
  hoist --version

With --json, standard output is one JSON object saying what was done, or
what went wrong. Everything else goes to standard error.

A game's files are beside its ROM, with its name. For Game (USA).gbc:
  Game (USA).labels  its library: where its code is
  Game (USA).pages   its library: the code it ran from RAM
  Game (USA).wasm    the module, unless -o says otherwise
A new game has no library yet: learn and add make it.

A PlayStation game is its disc's cue sheet (.cue) and needs the console's
BIOS (--bios). A game on several discs is an .m3u playlist: a text file
with the name of each disc's cue sheet, in order, one to a line. European
discs with LibCrypt copy protection need their .sbi file too, beside the
cue sheet with the same name.

A Game Boy Advance game needs the console's BIOS (--bios) too.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command: fn(&[String]) -> Result<ExitCode, String> = match args.first().map(String::as_str)
    {
        Some("build") => build,
        Some("learn") => learn::learn,
        Some("add") => add_cmd,
        Some("info") => info,
        Some("pack") => pack::pack,
        Some("unpack") => pack::unpack,
        Some("map") => map::map,
        Some("serve") => serve::serve,
        Some("bundle") => compile::bundle,
        Some("--version") => version,
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match command(&args[1..]) {
        Ok(code) => code,
        Err(e) => {
            if args.iter().any(|a| a == "--json") {
                println!("{}", failure(&e));
            }
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

/// What makes an error say which file or folder it is about.
fn at<E: std::fmt::Display>(path: impl AsRef<Path>) -> impl Fn(E) -> String {
    move |e| format!("{}: {e}", path.as_ref().display())
}

/// Say that `file` is refused, and why. Returns that for `--json`.
fn refused(file: &Path, e: String) -> Value {
    eprintln!("refused: {}: {e}", file.display());
    Value::object([
        ("file", file.display().to_string().into()),
        ("error", e.into()),
    ])
}

/// Read a ROM, or a game a console reads itself (a disc's cue sheet, or a
/// playlist of several), with the firmware (BIOS) at `bios`.
fn read_rom(path: &str, bios: Option<&str>) -> Result<Rom, String> {
    let firmware = match bios {
        Some(b) => Some(std::fs::read(b).map_err(at(b))?),
        None => None,
    };
    for c in consoles::ALL {
        if let Some(r) = c.load(Path::new(path), firmware.as_deref()) {
            let (bytes, data) = r?;
            return Ok(Rom::with_data(bytes, data));
        }
    }
    Ok(Rom::new(std::fs::read(path).map_err(at(path))?))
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

/// Take the option `name`, which has no value, out of `args`: whether it
/// was there.
fn flag(args: &mut Vec<String>, name: &str) -> bool {
    let given = args.len();
    args.retain(|a| a != name);
    args.len() != given
}

/// The one argument that is not an option: the ROM's path.
fn rom_arg(args: Vec<String>) -> Result<String, String> {
    if let Some(a) = args.iter().find(|a| a.starts_with('-')) {
        return Err(format!("unknown option {a}, or given twice"));
    }
    match <[String; 1]>::try_from(args) {
        Ok([rom]) => Ok(rom),
        Err(args) if args.is_empty() => Err("missing ROM path".into()),
        Err(args) => Err(format!(
            "give one ROM, not {}: {}\n(for a game on several discs, an .m3u playlist listing their cue sheets)",
            args.len(),
            args.join(", ")
        )),
    }
}

/// What a game's files are named after: its ROM's path without the
/// extension. For No-Intro dumps the name is the game's full name.
fn game_path(rom: &str) -> Result<PathBuf, String> {
    let rom = Path::new(rom);
    let stem = rom
        .file_stem()
        .ok_or_else(|| format!("{}: not a file", rom.display()))?;
    Ok(rom.with_file_name(stem))
}

fn info(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let bios = option(&mut args, "--bios")?;
    let rom_path = rom_arg(args)?;
    let rom = read_rom(&rom_path, bios.as_deref())?;
    println!("File      {}", rom_path);
    println!("Size      {} bytes", rom.data_len());
    println!("SHA-1     {}", rom.sha1());
    let Ok(console) = consoles::of(&rom) else {
        println!("Console   unknown");
        return Ok(ExitCode::from(1));
    };
    println!("Console   {}", console.name());
    let mut inspection = console.inspect(rom.bytes());
    if let Err(e) = console.ready(Path::new(&rom_path), rom.bytes()) {
        inspection.problems.push(e);
    }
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

/// The library of the ROM at `path`, and its console.
fn open(rom: &Rom, path: &str) -> Result<(library::Entry, &'static dyn Console), String> {
    let console = consoles::of(rom)?;
    let entry = library::Entry::open(&game_path(path)?, rom, console)?;
    let labels = entry.labels_path();
    if entry.is_new() {
        eprintln!("library: none yet: no {}", labels.display());
    } else {
        eprintln!("library: {} in {}", entry.meta.title, labels.display());
    }
    Ok((entry, console))
}

fn version(_: &[String]) -> Result<ExitCode, String> {
    println!("hoist {}", hoist_core::VERSION);
    Ok(ExitCode::SUCCESS)
}

/// What a command did, for `--json`: what every command says, then `more`.
fn report(entry: &library::Entry, more: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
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

/// What went wrong, for `--json`.
fn failure(error: &str) -> Value {
    Value::object([
        ("ok", false.into()),
        ("hoist", hoist_core::VERSION.into()),
        ("error", error.into()),
    ])
}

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

fn build(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let work = option(&mut args, "--work")?;
    let out = option(&mut args, "-o")?;
    let bios = option(&mut args, "--bios")?;
    let optimise = flag(&mut args, "--optimise");
    let json = flag(&mut args, "--json");
    let rom_path = rom_arg(args)?;
    let rom = read_rom(&rom_path, bios.as_deref())?;
    let (entry, console) = open(&rom, &rom_path)?;
    console.ready(Path::new(&rom_path), rom.bytes())?;
    let out = match out {
        Some(out) => PathBuf::from(out),
        None => library::beside(&game_path(&rom_path)?, "wasm"),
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
    hoist_toolchain::write_runtime(console, &gen_dir)?;
    let sha1 = rom.sha1().to_string();
    // A disc's image is large, and so is what the compiler needs.
    let embedded = match console.embedded(rom.bytes()) {
        Some(embedded) => embedded,
        None => rom.bytes().to_vec(),
    };
    drop(rom);
    let game = compile::Game {
        title: &entry.meta.title,
        sha1: &sha1,
        rom: embedded,
    };
    let built = work.dir.join("hoist_module.wasm");
    compile::Compiler::new(&[console])?.compile(
        console,
        game,
        (&gen_dir, &program),
        &work.dir,
        &built,
        optimise,
    )?;
    std::fs::copy(&built, &out)
        .map_err(|e| format!("copying {} to {}: {e}", built.display(), out.display()))?;
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    eprintln!("wrote {} ({size} bytes)", out.display());
    eprintln!("note: the module contains the game; do not share or commit it");
    if json {
        let done = [
            ("module", out.display().to_string().into()),
            ("bytes", size.into()),
            ("instructions", program.instructions.into()),
            ("optimised", optimise.into()),
        ];
        println!("{}", report(&entry, done));
    }
    Ok(ExitCode::SUCCESS)
}

/// Discover, check and generate the program. Returns how many instructions
/// it compiles.
fn generate_program(
    console: &dyn Console,
    bytes: &[u8],
    entry: &library::Entry,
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
        ran: &learn::ran_in(&pages),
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

fn add_cmd(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let file = needed(&mut args, "--labels")?;
    let bios = option(&mut args, "--bios")?;
    let rom_path = rom_arg(args)?;
    let rom = read_rom(&rom_path, bios.as_deref())?;
    let (entry, console) = open(&rom, &rom_path)?;
    let new = entry.add_code(&read_code_labels(&file, &rom, console)?, false)?;
    eprintln!("library: {new} code labels imported from {file}");
    Ok(ExitCode::SUCCESS)
}

/// Code locations from a hoist-labels file, which must be for this ROM.
fn read_code_labels(path: &str, rom: &Rom, console: &dyn Console) -> Result<Vec<Loc>, String> {
    let text = std::fs::read_to_string(path).map_err(at(path))?;
    let f = labels::parse(&text).map_err(at(path))?;
    if f.platform.as_deref().is_some_and(|p| p != console.id()) {
        return Err(at(path)("labels for another console"));
    }
    if f.game.as_ref().is_some_and(|g| !rom.is(&g.sha1, None)) {
        return Err(at(path)("labels for another ROM"));
    }
    Ok(f.labels.iter().map(|l| l.loc).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_taken_out() {
        let mut args: Vec<String> = ["--labels", "l", "rom", "-o"].map(String::from).into();
        assert_eq!(needed(&mut args, "--labels").as_deref(), Ok("l"));
        assert!(needed(&mut args, "--labels").is_err());
        assert!(option(&mut args, "-o").is_err());
        assert_eq!(option(&mut args, "--bios"), Ok(None));
        assert_eq!(args, ["rom", "-o"]);
        assert!(rom_arg(args).is_err());
        let roms = |v: &[&str]| rom_arg(v.iter().map(|s| s.to_string()).collect());
        assert_eq!(roms(&["a.gb"]).as_deref(), Ok("a.gb"));
        assert!(roms(&[]).is_err());
        assert!(roms(&["a (Disc 1).cue", "a (Disc 2).cue"]).is_err());
    }

    /// A game that needs a BIOS says so before anything else is looked at:
    /// the disc here isn't there to read, nor are the labels.
    #[test]
    fn a_missing_bios_is_said_at_once() {
        let folder = Work::temporary().unwrap();
        let file = |name: &str| folder.dir.join(name).display().to_string();
        let disc = "FILE \"none.bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n";
        std::fs::write(file("disc.cue"), disc).unwrap();
        std::fs::write(file("discs.m3u"), "disc.cue\n").unwrap();
        let mut advance = vec![0; 0xC0];
        advance[4..8].copy_from_slice(&[0x24, 0xFF, 0xAE, 0x51]);
        advance[0xB2] = 0x96;
        std::fs::write(file("game.gba"), advance).unwrap();
        let (misses, labels) = (folder.dir.display().to_string(), file("none.labels"));
        for (game, console) in [
            ("disc.cue", "PlayStation"),
            ("discs.m3u", "PlayStation"),
            ("game.gba", "Game Boy Advance"),
        ] {
            let game = file(game);
            let said = [
                build(std::slice::from_ref(&game)),
                learn::learn(&[game.clone(), misses.clone()]),
                add_cmd(&["--labels".into(), labels.clone(), game.clone()]),
                info(&[game]),
            ];
            let needs = format!("a {console} game needs the console's BIOS: add --bios <file>");
            for result in said {
                assert_eq!(result.err(), Some(needs.clone()));
            }
        }
    }

    #[test]
    fn a_failure_is_one_line_of_json() {
        let text = failure("a \"b\"\nc").to_string();
        assert_eq!(text.lines().count(), 1);
        let back = hoist_util::json::parse(&text).unwrap();
        assert_eq!(
            back.get("error").and_then(Value::as_str),
            Some("a \"b\"\nc")
        );
    }

    #[test]
    fn files_are_named_after_the_rom() {
        for (rom, game) in [
            ("roms/Tetris (World).gb", "roms/Tetris (World)"),
            ("Super Mario Bros. 3 (USA).nes", "Super Mario Bros. 3 (USA)"),
            (
                "/psx/Metal Gear Solid (Europe).m3u",
                "/psx/Metal Gear Solid (Europe)",
            ),
            ("Game (Disc 1).cue", "Game (Disc 1)"),
        ] {
            assert_eq!(game_path(rom).as_deref(), Ok(Path::new(game)));
        }
        assert!(game_path("..").is_err());
        // The name's own dots are no extension.
        assert_eq!(
            library::beside(Path::new("a/Super Mario Bros. 3 (USA)"), "wasm"),
            Path::new("a/Super Mario Bros. 3 (USA).wasm")
        );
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
