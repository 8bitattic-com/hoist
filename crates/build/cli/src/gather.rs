//! Merging what players' games found into the library.
//!
//! A game module notes the code it had to interpret, and the player saves
//! that as a misses file, and what the game read of its discs as a recording.
//! Those of every player go in one folder, with any labels files, such as a
//! converted disassembly. What a file is, and which game's, is read from it.
//! Each is checked to be possible for the game, then goes in its library: ROM
//! code as labels, RAM code as pages, reads as the disc map. The misses and
//! recordings are then no longer needed.

use crate::at;
use crate::labels::{self, Label};
use crate::library::{Entry, Profile};
use hoist_core::files::{self, CodePage, MAX_FILE, MISSES_FORMAT};
use hoist_disc::Game;
use hoist_disc::map::{Map, READS_FORMAT};
use hoist_discovery::{Loc, RAM_SPACE};
use hoist_toolchain::{Console, SavedPlay};
use hoist_util::json::{self, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// What came of a folder of files.
#[derive(Default)]
pub struct Gathered {
    pub labels: usize,
    pub pages: usize,
    pub instructions: usize,
    /// Pages the library has no room for.
    pub left_out: usize,
    /// Whether the disc map has more.
    pub map: bool,
    /// The files that are in the library now.
    pub used: Vec<PathBuf>,
    /// Those of them that are no longer needed: not labels files, which
    /// people make, nor ones with pages there was no room for.
    spent: Vec<PathBuf>,
    /// The files with something wrong, and what.
    pub refused: Vec<(PathBuf, String)>,
    /// How many files are another game's, or something else.
    pub others: usize,
}

/// What a file adds.
enum Found {
    Misses(Vec<Loc>, Vec<CodePage>),
    Reads(Value),
    Labels(Vec<Label>),
}

impl Gathered {
    /// Whether the library has anything it hadn't.
    pub fn changed(&self) -> bool {
        self.labels + self.pages + self.instructions > 0 || self.map
    }

    fn refuse(&mut self, path: PathBuf, e: String) {
        eprintln!("refused: {}: {e}", path.display());
        self.refused.push((path, e));
    }

    /// Delete the files that are no longer needed. Returns the ones that are
    /// gone.
    pub fn delete(&self) -> Vec<&Path> {
        let gone = |path: &&Path| match std::fs::remove_file(path) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("warning: {} not deleted: {e}", path.display());
                false
            }
        };
        self.spent
            .iter()
            .map(PathBuf::as_path)
            .filter(gone)
            .collect()
    }
}

/// Merge the files in the folder `dir`, or the file, into the library `entry`
/// of the game in the image `rom`, whose discs are `game`'s.
pub fn gather(
    dir: &Path,
    entry: &Entry,
    console: &dyn Console,
    rom: &[u8],
    game: &Game,
) -> Result<Gathered, String> {
    let mut gathered = Gathered::default();
    let mut found = Vec::new();
    if std::fs::metadata(dir).map_err(at(dir))?.is_dir() {
        walk(dir, &mut found, &mut gathered).map_err(at(dir))?;
    } else {
        found.push(dir.to_path_buf());
    }
    found.sort();
    let own = std::fs::canonicalize(entry.labels_path()).ok();
    if own.is_some() {
        found.retain(|f| std::fs::canonicalize(f).ok() != own);
    }

    let runs_at = console.runs_at(rom)?;
    let mut ran = Vec::new();
    // The pages in the files, and which of the used files each is from.
    let mut pages: Vec<CodePage> = Vec::new();
    let mut from: Vec<usize> = Vec::new();
    let mut code: Vec<Label> = Vec::new();
    let mut reads = Vec::new();
    // The library's now, so that one that is damaged is said first.
    let mut map = entry.map(game)?;
    for path in found {
        match read(&path, &entry.meta, &*runs_at) {
            Ok(None) => {
                gathered.others += 1;
                continue;
            }
            Err(e) => {
                gathered.refuse(path, e);
                continue;
            }
            Ok(Some(Found::Misses(locations, new))) => {
                ran.extend(locations);
                from.extend(new.iter().map(|_| gathered.used.len()));
                pages.extend(new);
            }
            Ok(Some(Found::Labels(labels))) => code.extend(labels),
            Ok(Some(Found::Reads(doc))) => {
                if let Err(e) = map.add(&doc) {
                    gathered.refuse(path, e);
                    continue;
                }
                reads.push(doc);
            }
        }
        gathered.used.push(path);
    }

    for learned in [false, true] {
        let some = code.iter().filter(|l| l.learned == learned);
        let locs: Vec<Loc> = some.map(|l| l.loc).collect();
        if !locs.is_empty() {
            gathered.labels += entry.add_code(&locs, learned)?;
        }
    }
    let mut unsaved = HashSet::new();
    if !ran.is_empty() || !pages.is_empty() {
        let learned = learn(entry, console, rom, ran, &pages)?;
        let added = entry.add_pages(pages)?;
        gathered.labels += entry.add_code(&learned, true)?;
        gathered.pages = added.pages;
        gathered.instructions = added.instructions;
        gathered.left_out = added.left_out.len();
        unsaved.extend(added.left_out.iter().map(|&n| from[n]));
        if added.rewritten > 0 {
            eprintln!(
                "library: {} pages not needed: more versions of code that rewrites itself",
                added.rewritten
            );
        }
    }
    if !reads.is_empty() {
        // From the file as it is now, which another command may have added to.
        gathered.map = entry.add_to_map(game, |map: &mut Map| {
            let new = reads.iter().filter_map(|doc| map.add(doc).ok());
            new.filter(|&new| new).count() > 0
        })?;
    }

    let spent = |&(n, path): &(usize, &PathBuf)| {
        !unsaved.contains(&n) && path.extension().is_some_and(|x| x == "json")
    };
    let used = gathered.used.iter().enumerate();
    gathered.spent = used.filter(spent).map(|(_, path)| path.clone()).collect();
    report(&gathered, unsaved.len());
    Ok(gathered)
}

fn report(gathered: &Gathered, unsaved: usize) {
    let Gathered {
        labels,
        pages,
        instructions,
        left_out,
        used,
        refused,
        others,
        ..
    } = gathered;
    let map = if gathered.map { ", a new disc map" } else { "" };
    eprintln!(
        "misses: {} files used, {} refused, {others} not this game's",
        used.len(),
        refused.len()
    );
    eprintln!(
        "library: {labels} new code labels, {pages} new pages of RAM code, {instructions} new instructions in RAM{map}"
    );
    if *left_out > 0 {
        eprintln!(
            "library: no room for {left_out} more pages of RAM code, from {unsaved} files; the code in them stays on the interpreter"
        );
    }
}

/// Where in ROM a build with the library `entry` has to start looking, to
/// find all that `ran` and what ran from `new` pages.
fn learn(
    entry: &Entry,
    console: &dyn Console,
    rom: &[u8],
    mut ran: Vec<Loc>,
    new: &[CodePage],
) -> Result<Vec<Loc>, String> {
    let mut pages = entry.pages()?;
    files::merge_pages(&mut pages, new.to_vec());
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
    ran.extend(in_pages);
    let (symbols, learned) = entry.code()?;
    let play = SavedPlay {
        ran: &ran,
        pages: &pages,
    };
    Ok(hoist_toolchain::plan(console, rom, symbols, learned, &play)?.learned)
}

/// The instructions run from `pages`.
pub fn ran_in(pages: &[CodePage]) -> Vec<Loc> {
    // Each page's first place is the page itself.
    pages.iter().flat_map(|p| p.places().skip(1)).collect()
}

/// Every `.json` and `.labels` file in `dir` and the folders in it. A folder
/// in it that can't be read is refused.
fn walk(dir: &Path, found: &mut Vec<PathBuf>, gathered: &mut Gathered) -> std::io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if item.file_type()?.is_dir() {
            if let Err(e) = walk(&path, found, gathered) {
                gathered.refuse(path, e.to_string());
            }
        } else if path
            .extension()
            .is_some_and(|x| x == "json" || x == "labels")
            && !path.is_dir()
        {
            found.push(path);
        }
    }
    Ok(())
}

/// Read the file at `path`: `None` if it is another game's, or nothing the
/// library takes. One that is damaged, or names what `game` can't have run,
/// is an error, as what it says would stay in the library.
fn read(
    path: &Path,
    game: &Profile,
    runs_at: &dyn Fn(Loc) -> bool,
) -> Result<Option<Found>, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_FILE {
        return Err(format!("{size} bytes is too large"));
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let possible =
        |mut places: Box<dyn Iterator<Item = Loc> + '_>| match places.find(|l| !runs_at(*l)) {
            Some(l) => Err(format!("this game can't run code at {l}")),
            None => Ok(()),
        };
    if path.extension().is_some_and(|x| x == "labels") {
        let file = labels::parse(&text)?;
        let of = file.game.ok_or("it doesn't say which ROM it is for")?;
        let of = files::Game {
            console: file.platform.as_deref().unwrap_or(&game.console),
            title: "",
            sha1: &of.sha1,
        };
        if !game.is_game(&of) {
            return Ok(None);
        }
        possible(Box::new(file.labels.iter().map(|l| l.loc)))?;
        return Ok(Some(Found::Labels(file.labels)));
    }
    let doc = json::parse(&text)?;
    if !game.is_game(&files::game_of(&doc)) {
        return Ok(None);
    }
    match files::format_of(&doc) {
        MISSES_FORMAT => {
            let locations = files::read_misses(&doc)?;
            let pages = files::read_miss_pages(&doc)?;
            let in_pages = pages.iter().flat_map(CodePage::places);
            possible(Box::new(locations.iter().copied().chain(in_pages)))?;
            Ok(Some(Found::Misses(locations, pages)))
        }
        READS_FORMAT => Ok(Some(Found::Reads(doc))),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rom::Rom;
    use crate::tests::Folder;
    use hoist_disc::Disc;

    /// An NES game: a loop at 8000, and code at 9000 nothing jumps to.
    fn rom() -> Rom {
        let mut bytes = b"NES\x1a\x02\x01".to_vec();
        bytes.resize(16 + 0x8000 + 0x2000, 0);
        let code = &mut bytes[16..];
        code[..3].copy_from_slice(&[0x4C, 0x00, 0x80]);
        code[0x1000..0x1003].copy_from_slice(&[0x4C, 0x00, 0x90]);
        for vector in [0x7FFA, 0x7FFC, 0x7FFE] {
            code[vector + 1] = 0x80;
        }
        Rom::new(bytes)
    }

    /// Gathers what is in `misses`, into a library in `library`, as if the
    /// game had a disc of 200 sectors too.
    fn gather_in(folder: &Folder, rom: &Rom) -> Result<(Gathered, Entry), String> {
        let console = &hoist_nes_build::NesConsole;
        let entry = Entry::open(&folder.path("library/Game"), rom, None, console)?;
        let disc = Disc {
            sector_size: 1,
            files: vec![],
            image: &[0; 200],
            chunk: 64,
            about: Value::Null,
        };
        let game = Game {
            console: "nes",
            name: "Game",
            sha1: rom.sha1(),
            discs: &[disc],
        };
        let gathered = gather(&folder.path("misses"), &entry, console, rom.bytes(), &game)?;
        assert_eq!(entry.map(&game)?.is_empty(), !gathered.map);
        Ok((gathered, entry))
    }

    fn misses(sha1: &str, at: &str, pages: &[CodePage]) -> String {
        let game = files::Game {
            console: "nes",
            title: "T",
            sha1,
        };
        files::write_misses(game, &[Loc::parse(at).unwrap()], pages)
    }

    #[test]
    fn every_kind_of_file_goes_in_the_library() {
        let folder = Folder::new("gather");
        let rom = rom();
        let sha1 = rom.sha1();
        let page = |n: u32| CodePage {
            addr: 0x200,
            bytes: [&n.to_le_bytes()[..], &[0; 0xFF]].concat(),
            ran: vec![0x200],
        };
        let reads = |sha1: &str, runs: &str| {
            format!(r#"{{"format":"hoist-reads-1","console":"nes","sha1":"{sha1}","runs":{runs}}}"#)
        };
        let labels = |sha1: &str, at: &str| {
            format!("# hoist-labels 1\n# platform nes\ngame sha1={sha1}\ncode {at}\n")
        };
        for (file, text) in [
            ("ann/a.json", misses(sha1, "00:9000", &[page(1)])),
            ("ben/b.json", misses(sha1, "00:9000", &[page(2)])),
            ("ben/reads.json", reads(sha1, "[[1,0,0,16],[2,0,128,16]]")),
            ("known.labels", labels(sha1, "02:c000")),
            // Another game's, or nothing we know.
            ("x/misses.json", misses("ff", "00:9000", &[])),
            ("x/reads.json", reads("ff", "[]")),
            ("x/other.labels", labels("ff", "00:8000")),
            ("x/package.json", "{}".into()),
            // Damaged.
            ("y/cut.json", "{".into()),
            ("y/misses.json", misses(sha1, "77:9000", &[])),
            ("y/reads.json", reads(sha1, "[[1,0,0,900]]")),
            ("y/bad.labels", labels(sha1, "77:9000")),
            ("y/whose.labels", "# hoist-labels 1\ncode 00:9000\n".into()),
            ("notes.txt", "".into()),
        ] {
            folder.write(&format!("misses/{file}"), text);
        }
        let (gathered, entry) = gather_in(&folder, &rom).unwrap();
        assert_eq!((gathered.used.len(), gathered.others), (4, 4));
        assert_eq!(gathered.refused.len(), 5);
        assert_eq!((gathered.labels, gathered.pages), (2, 2));
        assert!(gathered.changed() && gathered.map);
        let at = |loc| vec![Loc::parse(loc).unwrap()];
        assert_eq!(entry.code(), Ok((at("02:c000"), at("00:9000"))));

        // Labels files, and what wasn't used, stay.
        assert_eq!(gathered.delete().len(), 3);
        for file in [
            "known.labels",
            "x/misses.json",
            "y/cut.json",
            "y/bad.labels",
        ] {
            assert!(folder.path("misses").join(file).exists(), "{file}");
        }
        assert!(!folder.path("misses/ann/a.json").exists());
    }

    #[test]
    fn files_there_was_no_room_for_stay() {
        let folder = Folder::new("gather-full");
        let rom = rom();
        let page = |n: u32| CodePage {
            addr: 0x200,
            bytes: n.to_le_bytes().to_vec(),
            ran: vec![0x200],
        };
        // A file has more versions of a page than a library takes.
        let all: Vec<_> = (0..300).map(page).collect();
        folder.write("misses/a.json", misses(rom.sha1(), "00:8000", &all[..200]));
        folder.write("misses/b.json", misses(rom.sha1(), "00:8000", &all));
        let (gathered, entry) = gather_in(&folder, &rom).unwrap();
        assert_eq!((gathered.pages, gathered.left_out), (256, 44));
        assert_eq!(entry.pages().unwrap().len(), 256);
        assert_eq!(gathered.used.len(), 2);
        assert_eq!(gathered.delete(), [folder.path("misses/a.json")]);
        // One that can't be deleted is no error.
        assert!(gathered.delete().is_empty());
    }

    #[test]
    fn the_library_itself_is_no_misses() {
        let folder = Folder::new("gather-own");
        let rom = rom();
        folder.write("library/a.json", misses(rom.sha1(), "00:9000", &[]));
        std::os::unix::fs::symlink("library", folder.path("misses")).unwrap();
        for used in [1, 1] {
            let (gathered, _) = gather_in(&folder, &rom).unwrap();
            assert_eq!((gathered.used.len(), gathered.others), (used, 0));
        }
    }
}
