mod build;
mod compile;
mod consoles;
mod game;
mod gather;
mod labels;
mod library;
mod lock;
mod publish;
mod rom;
mod serve;

use hoist_util::json::Value;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "\
usage:
  hoist build [options] <game folder>
      Build a game: its module, and its discs packed if it is on any, in the
      folder publish in the game's. First merges what players' games found,
      in the folder misses, into the game's library.
        --bios <file or folder>   the console's BIOS, not in <game>/bios
        --misses <folder>         what players sent, not in <game>/misses
        --library <folder>        the library, not in <game>/library
        --out <folder>            where to publish, not in <game>/publish
        --delete                  delete the misses and recordings of disc
                                  reads that are in the library, once the
                                  build has worked
        --optimise                make a faster module, in about three times
                                  as long, and with more memory
        --work <folder>           put the build's own files, such as the Rust
                                  it generates, in this folder, and keep them
        --json                    print a JSON object saying what was done
  hoist info [--bios <file or folder>] <game folder>
      Identify a game.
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

A game's folder has:
  Game (USA).gbc  its ROM, or its discs' cue sheets (.cue) and their files
  bios/           the console's BIOS, which PlayStation and Game Boy Advance
                  games need. The newest one for the game's region is used
  misses/         files from the player, in any folders: misses, recordings
                  of disc reads, and labels files (.labels)
  library/        what is known of the game, which builds add to: back it up
  publish/        all that a player needs, and nothing else
Only the ROM and BIOS need be there.

In place of the folder, give the ROM if there are several in it, and in place
of a disc's cue sheet, an .m3u playlist: a text file with the name of each
disc's cue sheet, in order, one to a line. Discs named Game (Disc 1).cue,
Game (Disc 2).cue and so on need none. European discs with LibCrypt copy
protection need their .sbi file too, beside the cue sheet with the same name.
";

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).map(|a| a.into_string());
    let args: Vec<String> = match args.collect() {
        Ok(args) => args,
        Err(a) => {
            eprintln!("error: {}: not UTF-8", a.display());
            return ExitCode::from(2);
        }
    };
    let command: fn(&[String]) -> Result<ExitCode, String> = match args.first().map(String::as_str)
    {
        Some("build") => build::build,
        Some("info") => info,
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

/// Take the option `name`, which has no value, out of `args`: whether it
/// was there.
fn flag(args: &mut Vec<String>, name: &str) -> bool {
    let given = args.len();
    args.retain(|a| a != name);
    args.len() != given
}

/// The one argument that is not an option: where the game is.
fn game_arg(args: Vec<String>) -> Result<String, String> {
    if let Some(a) = args.iter().find(|a| a.starts_with('-')) {
        return Err(format!("unknown option {a}, or given twice"));
    }
    match <[String; 1]>::try_from(args) {
        Ok([game]) => Ok(game),
        Err(args) if args.is_empty() => Err("give the game's folder".into()),
        Err(args) => Err(format!(
            "give one game, not {}: {}",
            args.len(),
            args.join(", ")
        )),
    }
}

fn info(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let bios = option(&mut args, "--bios")?;
    let game = game::find(&game_arg(args)?)?;
    let (rom, _) = game::read(&game, bios.as_deref(), None)?;
    for file in &game.files {
        println!("File      {}", file.display());
    }
    println!("Size      {} bytes", rom.data_len());
    println!("SHA-1     {}", rom.sha1());
    let Ok(console) = consoles::of(&rom) else {
        println!("Console   unknown");
        return Ok(ExitCode::from(1));
    };
    println!("Console   {}", console.name());
    let mut inspection = console.inspect(rom.bytes());
    if let Err(e) = console.ready(&game.files, rom.bytes()) {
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

fn version(_: &[String]) -> Result<ExitCode, String> {
    println!("hoist {}", hoist_core::VERSION);
    Ok(ExitCode::SUCCESS)
}

/// What went wrong, for `--json`.
fn failure(error: &str) -> Value {
    Value::object([
        ("ok", false.into()),
        ("hoist", hoist_core::VERSION.into()),
        ("error", error.into()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A new folder for a test, deleted after it.
    pub struct Folder(PathBuf);

    impl Folder {
        pub fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("hoist-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }

        pub fn path(&self, name: &str) -> PathBuf {
            match name {
                "" => self.0.clone(),
                name => self.0.join(name),
            }
        }

        pub fn arg(&self, name: &str) -> String {
            self.path(name).display().to_string()
        }

        /// Write a file, in folders made if need be.
        pub fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
            let path = self.path(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn options_are_taken_out() {
        let mut args: Vec<String> = ["--out", "o", "--json", "game", "--work"]
            .map(String::from)
            .into();
        assert_eq!(option(&mut args, "--out"), Ok(Some("o".into())));
        assert_eq!(option(&mut args, "--out"), Ok(None));
        assert!(option(&mut args, "--work").is_err());
        assert!(flag(&mut args, "--json") && !flag(&mut args, "--json"));
        assert_eq!(args, ["game", "--work"]);
        assert!(game_arg(args).is_err());
        let games = |v: &[&str]| game_arg(v.iter().map(|s| s.to_string()).collect());
        assert_eq!(games(&["a.gb"]).as_deref(), Ok("a.gb"));
        assert!(games(&[]).is_err());
        assert!(games(&["a (Disc 1).cue", "a (Disc 2).cue"]).is_err());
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
}
