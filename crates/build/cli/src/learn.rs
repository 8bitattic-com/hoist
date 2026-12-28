//! `hoist learn`: merge misses files into the library.
//!
//! A game module notes the code it had to interpret, and the test host saves
//! that as a misses file. Each is checked to be this game's and possible for
//! it, then its code goes into the game's library: ROM code as labels, RAM
//! code as pages. The file itself is then no longer needed.

use crate::library::Profile;
use crate::{flag, open, option, read_rom, report, rom_arg};
use hoist_core::files::{self, CodePage, MAX_FILE, MISSES_FORMAT};
use hoist_discovery::{Loc, RAM_SPACE};
use hoist_toolchain::SavedPlay;
use hoist_util::json::{self, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub fn learn(args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let bios = option(&mut args, "--bios")?;
    let delete = flag(&mut args, "--delete");
    let json = flag(&mut args, "--json");
    let dir = args
        .pop()
        .ok_or("missing the ROM and the folder of misses")?;
    let rom_path = rom_arg(args)?;
    let found = misses_files(Path::new(&dir))?;
    let rom = read_rom(&rom_path, bios.as_deref())?;
    let (entry, console) = open(&rom, &rom_path)?;
    let runs_at = console.runs_at(rom.bytes())?;

    let mut used = Vec::new();
    let mut ran = Vec::new();
    let mut new_pages = Vec::new();
    let mut others = 0usize;
    let mut refused = Vec::new();
    let mut added = files::Merged::default();
    let mut labels = 0;
    for path in found {
        match read(&path, &entry.meta, &*runs_at) {
            Ok(Some((locations, pages))) => {
                ran.extend(locations);
                new_pages.extend(pages);
                used.push(path);
            }
            Ok(None) => others += 1,
            Err(e) => {
                eprintln!("refused: {}: {e}", path.display());
                refused.push(Value::object([
                    ("file", Value::from(path.display().to_string())),
                    ("error", e.into()),
                ]));
            }
        }
    }
    if !used.is_empty() {
        let mut pages = entry.pages()?;
        files::merge_pages(&mut pages, new_pages.clone());
        ran.extend(ran_in(&pages));
        // A module gives every page its RAM code ran from. Without one there
        // are no bytes to compile, though labels may still find the code.
        let in_pages: HashSet<Loc> = ran_in(&pages).into_iter().collect();
        let lone: HashSet<&Loc> = ran
            .iter()
            .filter(|l| l.space == RAM_SPACE && !in_pages.contains(l))
            .collect();
        if !lone.is_empty() {
            eprintln!(
                "misses: {} instructions in RAM came without the page they ran from, so may not be learned",
                lone.len()
            );
        }
        let (symbols, learned) = entry.code()?;
        let play = SavedPlay {
            ran: &ran,
            pages: &pages,
        };
        let plan = hoist_toolchain::plan(console, rom.bytes(), symbols, learned, &play)?;
        added = entry.add_pages(new_pages)?;
        labels = entry.add_code(&plan.learned, true)?;
        eprintln!(
            "library: {labels} new code labels, {} new pages of RAM code, {} new instructions in RAM",
            added.pages, added.instructions
        );
        if added.left_out > 0 {
            eprintln!(
                "library: no room for {} more pages of RAM code; the code in them stays on the interpreter",
                added.left_out
            );
        }
        if added.rewritten > 0 {
            eprintln!(
                "library: {} pages not needed: more versions of code that rewrites itself",
                added.rewritten
            );
        }
    }
    eprintln!(
        "misses: {} files used, {} refused, {others} not this game's",
        used.len(),
        refused.len()
    );
    // Only now that the library has what they say.
    for path in &used {
        if delete {
            std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        if !json {
            println!("{}", path.display());
        }
    }
    let code = ExitCode::from(!refused.is_empty() as u8);
    if json {
        let used: Vec<String> = used.iter().map(|p| p.display().to_string()).collect();
        let done = [
            // Whether a build would now make another module.
            (
                "changed",
                (labels + added.pages + added.instructions > 0).into(),
            ),
            ("new_labels", labels.into()),
            ("new_pages", added.pages.into()),
            ("new_instructions", added.instructions.into()),
            ("pages_left_out", added.left_out.into()),
            ("used", used.into()),
            ("deleted", delete.into()),
            ("refused", Value::Array(refused)),
            ("others", others.into()),
        ];
        println!("{}", report(&entry, done));
    }
    Ok(code)
}

/// The instructions run from `pages`.
pub fn ran_in(pages: &[CodePage]) -> Vec<Loc> {
    // Each page's first place is the page itself.
    pages.iter().flat_map(|p| p.places().skip(1)).collect()
}

/// Every `.json` file in `dir` and the folders in it, sorted.
fn misses_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let err = |e: std::io::Error| format!("{}: {e}", dir.display());
    let mut found = Vec::new();
    for item in std::fs::read_dir(dir).map_err(err)? {
        let item = item.map_err(err)?;
        let (path, kind) = (item.path(), item.file_type().map_err(err)?);
        if kind.is_dir() {
            found.extend(misses_files(&path)?);
        } else if kind.is_file() && path.extension().is_some_and(|x| x == "json") {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// What a misses file says a game ran, and the pages of RAM it ran from.
type Misses = (Vec<Loc>, Vec<CodePage>);

/// Read the misses file at `path`: `None` if it is another game's, or no
/// misses file. One that is damaged, or names what `game` can't have run, is
/// an error, as what it says would stay in the library.
fn read(
    path: &Path,
    game: &Profile,
    runs_at: &dyn Fn(Loc) -> bool,
) -> Result<Option<Misses>, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_FILE {
        return Err(format!("{size} bytes is too large for a misses file"));
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let doc = json::parse(&text)?;
    if files::format_of(&doc) != MISSES_FORMAT || !game.is_game(&files::game_of(&doc)) {
        return Ok(None);
    }
    let locations = files::read_misses(&doc)?;
    let pages = files::read_miss_pages(&doc)?;
    let in_pages = pages.iter().flat_map(CodePage::places);
    if let Some(l) = locations
        .iter()
        .copied()
        .chain(in_pages)
        .find(|l| !runs_at(*l))
    {
        return Err(format!("this game can't run code at {l}"));
    }
    Ok(Some((locations, pages)))
}
