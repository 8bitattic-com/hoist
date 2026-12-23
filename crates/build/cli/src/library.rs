//! The game library: `library/<console>/<id>/code.labels`, one file per
//! game, in the `hoist-labels` format: which ROM it is, its title, notes
//! from its header, and every location known to hold code (from a
//! disassembly, and learned from play). Beside it, `code.pages` holds the
//! code games ran from RAM, which no address can stand for. It has the
//! game's own bytes, so it is never committed. [`crate::learn`] adds to both.
//!
//! The ROM itself is never part of the library.

use crate::labels::{self, Game, Label, LabelFile};
use crate::lock;
use crate::rom::Rom;
use hoist_core::files::{self, CodePage};
use hoist_discovery::Loc;
use hoist_toolchain::Console;
use hoist_util::json;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Which exact ROM a library entry describes.
pub struct Profile {
    /// The folder's name, such as `pokemon-yellow-version`.
    pub id: String,
    /// The game's name, from the ROM's file name when it was added.
    pub title: String,
    /// The console's id, such as `gb` or `nes` (the file's `# platform`).
    pub console: String,
    /// SHA-1 of the game's own bytes ([`Rom::sha1`]).
    pub sha1: String,
    /// Size of the game's own bytes.
    pub size: Option<usize>,
}

impl Profile {
    fn of(id: String, file: &LabelFile) -> Result<Profile, String> {
        let game = file.game.as_ref().ok_or("no game line")?;
        Ok(Profile {
            id,
            title: file.title.clone().ok_or("no title line")?,
            console: file.platform.clone().ok_or("no # platform line")?,
            sha1: game.sha1.clone(),
            size: game.size.map(|n| n as usize),
        })
    }
}

impl Profile {
    /// The game, as its misses files name it.
    pub fn game(&self) -> files::Game<'_> {
        files::Game {
            console: &self.console,
            title: &self.title,
            sha1: &self.sha1,
        }
    }

    /// Whether a misses file of `game` is this ROM's, whatever its title.
    pub fn is_game(&self, game: &files::Game) -> bool {
        game.console == self.console && game.sha1.eq_ignore_ascii_case(self.sha1.trim())
    }
}

pub struct Entry {
    pub dir: PathBuf,
    pub meta: Profile,
}

impl Entry {
    pub fn labels_path(&self) -> PathBuf {
        self.dir.join("code.labels")
    }

    fn pages_path(&self) -> PathBuf {
        self.dir.join("code.pages")
    }

    /// The pages of RAM code the library has for the game.
    pub fn pages(&self) -> Result<Vec<CodePage>, String> {
        let path = self.pages_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let text = std::fs::read_to_string(&path).map_err(|e| err(&e))?;
        let doc = json::parse(&text).map_err(|e| err(&e))?;
        let from = files::game_of(&doc);
        if !self.meta.is_game(&from) {
            return Err(err(&format!("from {from}, not {}", self.meta.game())));
        }
        files::read_miss_pages(&doc).map_err(|e| err(&e))
    }

    /// Add pages of RAM code, and save them if anything in them is new.
    pub fn add_pages(&self, new: Vec<CodePage>) -> Result<files::Merged, String> {
        let _lock = lock::dir(&self.dir, || {})?;
        let mut pages = self.pages()?;
        let added = files::merge_pages(&mut pages, new);
        if added.pages + added.instructions > 0 {
            let path = self.pages_path();
            let text = files::write_misses(self.meta.game(), &[], Some(&pages));
            replace(&path, &text).map_err(|e| format!("{}: not saved: {e}", path.display()))?;
        }
        Ok(added)
    }

    fn labels(&self) -> Result<LabelFile, String> {
        read(&self.labels_path())
    }

    /// Save the file, whole or not at all: labels learned from play can't
    /// be had again.
    fn save(&self, f: &LabelFile) -> Result<(), String> {
        let path = self.labels_path();
        let err = |e: &dyn std::fmt::Display| format!("{}: not saved: {e}", path.display());
        let text = labels::write(f);
        let back = labels::parse(&text).map_err(|e| err(&e))?;
        let kept = |f: &LabelFile| (f.platform.clone(), f.title.clone());
        if kept(&back) != kept(f) || back.game != f.game || back.labels != f.labels {
            return Err(err(&"it would not read back the same"));
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| err(&e))?;
        replace(&path, &text).map_err(|e| err(&e))
    }

    /// Code locations: `(imported, learned)`. Imported labels (a disassembly's)
    /// cover the whole game; learned ones are what play found on top.
    pub fn code(&self) -> Result<(Vec<Loc>, Vec<Loc>), String> {
        let (learned, imported): (Vec<Label>, Vec<Label>) =
            self.labels()?.labels.into_iter().partition(|l| l.learned);
        let locs = |v: Vec<Label>| v.into_iter().map(|l| l.loc).collect();
        Ok((locs(imported), locs(learned)))
    }

    /// Add code locations the file does not have yet, and save it. Returns
    /// how many were new.
    pub fn add_code(&self, locs: &[Loc], learned: bool) -> Result<usize, String> {
        // Another build may be adding to the file too.
        let _lock = lock::dir(&self.dir, || {})?;
        let mut f = self.labels()?;
        let known: std::collections::HashSet<Loc> = f.labels.iter().map(|l| l.loc).collect();
        let new: Vec<Label> = locs
            .iter()
            .filter(|l| !known.contains(l))
            .map(|&loc| Label { loc, learned })
            .collect();
        let n = new.len();
        f.labels.extend(new);
        f.labels.sort_by_key(|l| l.loc);
        self.save(&f)?;
        Ok(n)
    }
}

/// Make `text` the contents of the file at `path`. It is written beside it
/// and moved into place, so that stopping part way (a crash, a full disk)
/// leaves the file as it was.
fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    if std::fs::read(path).is_ok_and(|old| old == text.as_bytes()) {
        return Ok(());
    }
    let new = PathBuf::from(format!("{}.{}.new", path.display(), std::process::id()));
    let written = std::fs::File::create(&new).and_then(|mut f| {
        f.write_all(text.as_bytes())?;
        // On the disk before its name is, or a power cut could leave the
        // name on an empty file.
        f.sync_all()?;
        std::fs::rename(&new, path)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written
}

fn read(path: &Path) -> Result<LabelFile, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = std::fs::read_to_string(path).map_err(|e| err(&e))?;
    labels::parse(&text).map_err(|e| err(&e))
}

fn library_dir() -> PathBuf {
    crate::repo_root().join("library")
}

/// The library entry for a ROM, found by hash.
pub fn find(rom: &Rom) -> Result<Option<Entry>, String> {
    find_in(&library_dir(), rom)
}

/// [`find`] in the library at `library`. An entry that can't be read is an
/// error only if no other is the ROM's: it may be.
fn find_in(library: &Path, rom: &Rom) -> Result<Option<Entry>, String> {
    let Ok(consoles) = std::fs::read_dir(library) else {
        return Ok(None);
    };
    let mut unread = None;
    for c in consoles.filter_map(Result::ok) {
        let Ok(games) = std::fs::read_dir(c.path()) else {
            continue;
        };
        for g in games.filter_map(Result::ok) {
            let dir = g.path();
            let path = dir.join("code.labels");
            if !path.exists() {
                continue;
            }
            let id = g.file_name().to_string_lossy().into_owned();
            let meta = read(&path)
                .and_then(|f| Profile::of(id, &f).map_err(|e| format!("{}: {e}", path.display())));
            match meta {
                Ok(meta) if rom.is(&meta.sha1, meta.size) => return Ok(Some(Entry { dir, meta })),
                Ok(_) => {}
                Err(e) => unread = Some(e),
            }
        }
    }
    unread.map_or(Ok(None), Err)
}

/// The game's name as a slug, used as its id and folder name: tags in
/// brackets are dropped, accents folded, apostrophes removed, and the
/// article No-Intro moves to the end (`Legend of Zelda, The`) dropped.
/// `Pokémon Yellow Version (US/EU)` becomes `pokemon-yellow-version`.
fn slug(title: &str) -> String {
    let mut name = String::new();
    let mut depth = 0;
    for c in without_moved_article(title).chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            _ if depth == 0 => name.push(c),
            _ => {}
        }
    }
    let mut out = String::new();
    for c in name.to_lowercase().chars() {
        let c = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            '\'' | '’' => continue,
            c => c,
        };
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// `Legend of Zelda, The - Link's Awakening` without its `, The`: only
/// where it ends a name, not `, Then...`.
fn without_moved_article(title: &str) -> String {
    const ARTICLE: &str = ", The";
    let mut out = String::new();
    let mut rest = title;
    while let Some(i) = rest.find(ARTICLE) {
        let after = &rest[i + ARTICLE.len()..];
        out.push_str(&rest[..i]);
        if after.starts_with(|c: char| c.is_alphanumeric()) {
            out.push_str(ARTICLE);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Add a ROM to the library, or refresh its entry: its header notes and
/// which ROM it is. A new entry is named from `title` (the
/// caller passes the file name), or else the cartridge title; an existing
/// entry keeps its id and title, which misses files are checked against.
pub fn add(rom: &Rom, console: &dyn Console, title: Option<String>) -> Result<Entry, String> {
    add_in(&library_dir(), rom, console, title)
}

/// [`add`] to the library at `library`.
fn add_in(
    library: &Path,
    rom: &Rom,
    console: &dyn Console,
    title: Option<String>,
) -> Result<Entry, String> {
    // Only one at a time looks for the ROM and picks a new entry's name.
    let _lock = lock::dir(library, || {})?;
    let existing = find_in(library, rom)?;
    let _entry_lock = match &existing {
        Some(e) => Some(lock::dir(&e.dir, || {})?),
        None => None,
    };
    let header = console.inspect(rom.bytes()).header;
    let (dir, id, mut file) = match existing {
        Some(e) => {
            let file = e.labels()?;
            (e.dir, e.meta.id, file)
        }
        None => {
            // The cartridge's own title, for when the file name gives none.
            let header_title = header
                .iter()
                .find(|f| f.label == "Title")
                .map(|f| f.value.clone());
            let title = title
                .or(header_title)
                .unwrap_or_else(|| rom.sha1().to_string());
            // On one line, as the file has it.
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut id = slug(&title);
            if id.is_empty() {
                id = rom.sha1().to_string();
            }
            // Another image with the same name (another version or region)
            // gets the start of its hash added.
            let console_dir = library.join(console.id());
            if console_dir.join(&id).join("code.labels").exists() {
                id = format!("{id}-{}", &rom.sha1()[..8]);
            }
            let file = LabelFile {
                title: Some(title),
                ..Default::default()
            };
            (console_dir.join(&id), id, file)
        }
    };
    file.platform = Some(console.id().to_string());
    file.game = Some(Game {
        sha1: rom.sha1().to_string(),
        size: Some(rom.data_len() as u64),
    });
    file.notes = header
        .iter()
        .map(|f| format!("{}: {}", f.label, f.value))
        .collect();
    let meta = Profile::of(id, &file)?;
    let entry = Entry { dir, meta };
    entry.save(&file)?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_from_titles() {
        assert_eq!(
            slug("Pokémon Yellow Version (US/EU)"),
            "pokemon-yellow-version"
        );
        assert_eq!(
            slug("Legend of Zelda, The - Link's Awakening DX (U) (V1.2)"),
            "legend-of-zelda-links-awakening-dx"
        );
        assert_eq!(
            slug("Legend of Zelda, The (USA) (Rev 1)"),
            "legend-of-zelda"
        );
        assert_eq!(slug("Rocky, Theodore"), "rocky-theodore");
        assert_eq!(slug("POKEMON YELLOW"), "pokemon-yellow");
        assert_eq!(
            slug("Super Mario Bros. Deluxe [!]"),
            "super-mario-bros-deluxe"
        );
    }

    /// An empty folder for one test's library.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hoist-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file(rom: &Rom, title: &str) -> LabelFile {
        LabelFile {
            platform: Some("gb".into()),
            title: Some(title.into()),
            game: Some(Game {
                sha1: rom.sha1().into(),
                size: Some(rom.data_len() as u64),
            }),
            ..Default::default()
        }
    }

    fn entry(library: &Path, id: &str, rom: &Rom) -> Entry {
        let f = file(rom, id);
        let entry = Entry {
            dir: library.join("gb").join(id),
            meta: Profile::of(id.into(), &f).unwrap(),
        };
        entry.save(&f).unwrap();
        entry
    }

    #[test]
    fn misses_are_matched_by_hash() {
        let rom = Rom::new(b"game".to_vec());
        let meta = Profile::of("game".into(), &file(&rom, "Game")).unwrap();
        let upper = rom.sha1().to_uppercase();
        let other = Rom::new(b"other".to_vec());
        for (console, title, sha1, same) in [
            ("gb", "Game", rom.sha1(), true),
            ("gb", "Renamed", upper.as_str(), true),
            ("gb", "Game", other.sha1(), false),
            ("nes", "Game", rom.sha1(), false),
            ("gb", "Game", "", false),
        ] {
            let game = files::Game {
                console,
                title,
                sha1,
            };
            assert_eq!(meta.is_game(&game), same, "{game}");
        }
    }

    #[test]
    fn a_failed_save_leaves_the_file() {
        let library = scratch("failed-save");
        let rom = Rom::new(b"game".to_vec());
        let entry = entry(&library, "game", &rom);
        let at = |addr| Loc { space: 1, addr };
        assert_eq!(entry.add_code(&[at(0x4000)], true), Ok(1));
        let before = std::fs::read(entry.labels_path()).unwrap();

        // A folder where the new file would be written.
        let new = entry
            .dir
            .join(format!("code.labels.{}.new", std::process::id()));
        std::fs::create_dir(&new).unwrap();
        assert!(entry.add_code(&[at(0x5000)], true).is_err());
        assert_eq!(std::fs::read(entry.labels_path()).unwrap(), before);

        // A file that would not read back.
        std::fs::remove_dir(&new).unwrap();
        assert!(entry.save(&file(&rom, "two\nlines")).is_err());
        assert_eq!(std::fs::read(entry.labels_path()).unwrap(), before);

        assert_eq!(entry.add_code(&[at(0x5000)], true), Ok(1));
        assert_eq!(entry.labels().unwrap().labels.len(), 2);
        assert_eq!(std::fs::read_dir(&entry.dir).unwrap().count(), 1);
        std::fs::remove_dir_all(library).unwrap();
    }

    #[test]
    fn pages_are_kept_beside_the_labels() {
        let library = scratch("pages");
        let rom = Rom::new(b"game".to_vec());
        let entry = entry(&library, "game", &rom);
        assert_eq!(entry.pages(), Ok(Vec::new()));
        let page = CodePage {
            addr: 0xC000,
            bytes: vec![1; 0x103],
            ran: vec![0xC000],
        };
        let added = |pages| entry.add_pages(pages).map(|m| (m.pages, m.instructions));
        assert_eq!(added(vec![page.clone()]), Ok((1, 1)));
        assert_eq!(added(vec![page.clone()]), Ok((0, 0)));
        assert_eq!(entry.pages(), Ok(vec![page]));
        // Another game's are not taken for this one's.
        let text = std::fs::read_to_string(entry.pages_path()).unwrap();
        std::fs::write(entry.pages_path(), text.replace(rom.sha1(), "0")).unwrap();
        assert!(entry.pages().is_err());
        std::fs::remove_dir_all(library).unwrap();
    }

    #[test]
    fn builds_at_once_keep_each_others_labels() {
        let library = scratch("labels-at-once");
        let rom = Rom::new(b"game".to_vec());
        entry(&library, "game", &rom);
        std::thread::scope(|s| {
            for space in 0..4 {
                let (library, rom) = (&library, &rom);
                s.spawn(move || {
                    let entry = find_in(library, rom).unwrap().unwrap();
                    for addr in 0..20 {
                        assert_eq!(entry.add_code(&[Loc { space, addr }], true), Ok(1));
                    }
                });
            }
        });
        let entry = find_in(&library, &rom).unwrap().unwrap();
        assert_eq!(entry.labels().unwrap().labels.len(), 4 * 20);
        std::fs::remove_dir_all(library).unwrap();
    }

    #[test]
    fn a_game_added_twice_at_once_is_one_entry() {
        let library = scratch("added-at-once");
        let mut bytes = b"NES\x1a\x01\x01".to_vec();
        bytes.resize(16 + 0x4000 + 0x2000, 0);
        let rom = Rom::new(bytes);
        let console = crate::consoles::of(&rom, None).unwrap();
        let ids: Vec<String> = std::thread::scope(|s| {
            let add = || {
                let title = Some("Game (USA)".to_string());
                add_in(&library, &rom, console, title).unwrap().meta.id
            };
            let threads: Vec<_> = (0..8).map(|_| s.spawn(add)).collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(ids, ["game"; 8]);
        std::fs::remove_dir_all(library).unwrap();
    }

    #[test]
    fn finds_a_game_past_broken_entries() {
        let library = scratch("broken-entries");
        let rom = Rom::new(b"game".to_vec());
        let other = Rom::new(b"other".to_vec());
        std::fs::create_dir_all(library.join("gb/empty")).unwrap();
        entry(&library, "game", &rom);
        assert!(find_in(&library, &other).unwrap().is_none());

        for id in ["a-broken", "z-broken"] {
            let broken = library.join("gb").join(id);
            std::fs::create_dir_all(&broken).unwrap();
            std::fs::write(broken.join("code.labels"), "").unwrap();
        }
        let found = find_in(&library, &rom).unwrap().unwrap();
        assert_eq!(found.meta.id, "game");
        // One of the broken ones may be this game's.
        assert!(find_in(&library, &other).is_err());
        std::fs::remove_dir_all(library).unwrap();
    }
}
