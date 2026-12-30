//! A game's library: what is known of one game, in two files beside its ROM
//! with the ROM's name. `<name>.labels`, in the `hoist-labels` format, says
//! which ROM it is, its title, notes from its header, and every location
//! known to hold code (from a disassembly, and learned from play).
//! `<name>.pages` holds the code it ran from RAM, which no address can stand
//! for. It has the game's own bytes, so it is not for sharing.
//! [`crate::learn`] adds to both, and neither need be there yet.

use crate::labels::{self, Game, Label, LabelFile};
use crate::lock;
use crate::rom::Rom;
use hoist_core::files::{self, CodePage};
use hoist_discovery::Loc;
use hoist_toolchain::Console;
use hoist_util::json;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Which exact ROM a library describes.
pub struct Profile {
    /// The game's name, from the ROM's file name when first learned from.
    pub title: String,
    /// The console's id, such as `gb` or `nes` (the file's `# platform`).
    pub console: String,
    /// SHA-1 of the game's own bytes ([`Rom::sha1`]).
    pub sha1: String,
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
    /// The files' path, up to their extensions.
    path: PathBuf,
    pub meta: Profile,
    /// What the labels file starts from when there is none.
    new: LabelFile,
}

/// The file of the game at `path` with `extension`. The game's name may have
/// dots of its own, which [`Path::with_extension`] would cut it at.
pub fn beside(path: &Path, extension: &str) -> PathBuf {
    let mut file = path.as_os_str().to_owned();
    file.push(".");
    file.push(extension);
    file.into()
}

impl Entry {
    /// The library at `path`, its files' path up to their extensions, for
    /// `rom`. What it has must be this ROM's. A new game's title is the
    /// files' name; header titles are short internal names (`ZELDA NAYRU`)
    /// and stay in the notes.
    pub fn open(path: &Path, rom: &Rom, console: &dyn Console) -> Result<Entry, String> {
        let header = console.inspect(rom.bytes()).header;
        let title = path.file_name().unwrap_or_default().to_string_lossy();
        let new = LabelFile {
            platform: Some(console.id().to_string()),
            // On one line, as the file has it.
            title: Some(title.split_whitespace().collect::<Vec<_>>().join(" ")),
            game: Some(Game {
                sha1: rom.sha1().to_string(),
                size: Some(rom.data_len() as u64),
            }),
            notes: header
                .iter()
                .map(|f| format!("{}: {}", f.label, f.value))
                .collect(),
            ..Default::default()
        };
        let mut entry = Entry {
            path: path.to_path_buf(),
            meta: Profile {
                title: String::new(),
                console: console.id().to_string(),
                sha1: rom.sha1().to_string(),
            },
            new,
        };
        let file = entry.labels()?;
        let err = |e: &str| format!("{}: {e}", entry.labels_path().display());
        let title = file.title.ok_or_else(|| err("no title line"))?;
        let game = file.game.ok_or_else(|| err("no game line"))?;
        if !rom.is(&game.sha1, game.size.map(|n| n as usize)) {
            return Err(err(&format!("for another ROM, {title}")));
        }
        entry.meta.title = title;
        Ok(entry)
    }

    pub fn labels_path(&self) -> PathBuf {
        beside(&self.path, "labels")
    }

    fn pages_path(&self) -> PathBuf {
        beside(&self.path, "pages")
    }

    /// Whether the game has no library yet.
    pub fn is_new(&self) -> bool {
        !self.labels_path().exists() && !self.pages_path().exists()
    }

    /// Keep other commands from adding to the files while the result is
    /// kept. It locks the folder they are in, as saving replaces them.
    fn lock(&self) -> Result<std::fs::File, String> {
        let dir = self.path.parent().filter(|d| !d.as_os_str().is_empty());
        lock::dir(dir.unwrap_or(Path::new(".")), || {})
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
        let _lock = self.lock()?;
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
        let path = self.labels_path();
        if !path.exists() {
            return Ok(self.new.clone());
        }
        let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let text = std::fs::read_to_string(&path).map_err(|e| err(&e))?;
        labels::parse(&text).map_err(|e| err(&e))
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
        // Another command may be adding to the file too.
        let _lock = self.lock()?;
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
pub fn replace(path: &Path, text: &str) -> std::io::Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty folder for one test.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hoist-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An NES game whose code is all `fill`.
    fn rom(fill: u8) -> Rom {
        let mut bytes = b"NES\x1a\x01\x01".to_vec();
        bytes.resize(16, 0);
        bytes.resize(16 + 0x4000 + 0x2000, fill);
        Rom::new(bytes)
    }

    fn open(dir: &Path, rom: &Rom, title: &str) -> Result<Entry, String> {
        Entry::open(&dir.join(title), rom, &hoist_nes_build::NesConsole)
    }

    fn at(addr: u32) -> Loc {
        Loc { space: 0, addr }
    }

    #[test]
    fn a_library_is_one_games() {
        let dir = scratch("one-game");
        let rom = rom(1);
        // Nothing is written until there is something to keep.
        let entry = open(&dir, &rom, "Game (USA)").unwrap();
        assert_eq!(entry.code(), Ok((vec![], vec![])));
        assert!(entry.is_new());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(entry.add_code(&[at(0x8000)], true), Ok(1));
        assert!(!entry.is_new() && dir.join("Game (USA).labels").exists());
        // Another game's in the same folder is its own.
        assert!(open(&dir, &self::rom(2), "Game (Japan)").unwrap().is_new());
        // The game keeps its first title, whatever its files are called now.
        std::fs::rename(entry.labels_path(), dir.join("Renamed.labels")).unwrap();
        let entry = open(&dir, &rom, "Renamed").unwrap();
        assert_eq!(entry.meta.title, "Game (USA)");
        assert_eq!(entry.code(), Ok((vec![], vec![at(0x8000)])));
        assert!(open(&dir, &self::rom(2), "Renamed").is_err());
        // A damaged file is not taken for a new game's.
        std::fs::write(dir.join("Game.labels"), "").unwrap();
        assert!(open(&dir, &rom, "Game").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn misses_are_matched_by_hash() {
        let dir = scratch("matched");
        let rom = rom(1);
        let meta = open(&dir, &rom, "Game").unwrap().meta;
        let upper = rom.sha1().to_uppercase();
        let other = self::rom(2);
        for (console, title, sha1, same) in [
            ("nes", "Game", rom.sha1(), true),
            ("nes", "Renamed", upper.as_str(), true),
            ("nes", "Game", other.sha1(), false),
            ("gb", "Game", rom.sha1(), false),
            ("nes", "Game", "", false),
        ] {
            let game = files::Game {
                console,
                title,
                sha1,
            };
            assert_eq!(meta.is_game(&game), same, "{game}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_save_leaves_the_file() {
        let dir = scratch("failed-save");
        let entry = open(&dir, &rom(1), "Game").unwrap();
        assert_eq!(entry.add_code(&[at(0x8000)], true), Ok(1));
        let before = std::fs::read(entry.labels_path()).unwrap();

        // A folder where the new file would be written.
        let new = dir.join(format!("Game.labels.{}.new", std::process::id()));
        std::fs::create_dir(&new).unwrap();
        assert!(entry.add_code(&[at(0x9000)], true).is_err());
        assert_eq!(std::fs::read(entry.labels_path()).unwrap(), before);

        // A file that would not read back.
        std::fs::remove_dir(&new).unwrap();
        let mut bad = entry.labels().unwrap();
        bad.title = Some("two\nlines".into());
        assert!(entry.save(&bad).is_err());
        assert_eq!(std::fs::read(entry.labels_path()).unwrap(), before);

        assert_eq!(entry.add_code(&[at(0x9000)], true), Ok(1));
        assert_eq!(entry.labels().unwrap().labels.len(), 2);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pages_are_kept_beside_the_labels() {
        let dir = scratch("pages");
        let rom = rom(1);
        let entry = open(&dir, &rom, "Game").unwrap();
        assert_eq!(entry.pages(), Ok(Vec::new()));
        let page = CodePage {
            addr: 0x200,
            bytes: vec![1; 0x103],
            ran: vec![0x200],
        };
        let added = |pages| entry.add_pages(pages).map(|m| (m.pages, m.instructions));
        assert_eq!(added(vec![page.clone()]), Ok((1, 1)));
        assert_eq!(added(vec![page.clone()]), Ok((0, 0)));
        assert_eq!(entry.pages(), Ok(vec![page]));
        // Another game's are not taken for this one's.
        let text = std::fs::read_to_string(entry.pages_path()).unwrap();
        std::fs::write(entry.pages_path(), text.replace(rom.sha1(), "0")).unwrap();
        assert!(entry.pages().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn commands_at_once_keep_each_others_labels() {
        let dir = scratch("labels-at-once");
        let rom = rom(1);
        std::thread::scope(|s| {
            for space in 0..4 {
                let (dir, rom) = (&dir, &rom);
                s.spawn(move || {
                    let entry = open(dir, rom, "Game").unwrap();
                    for addr in 0..20 {
                        assert_eq!(entry.add_code(&[Loc { space, addr }], true), Ok(1));
                    }
                });
            }
        });
        let entry = open(&dir, &rom, "Game").unwrap();
        assert_eq!(entry.labels().unwrap().labels.len(), 4 * 20);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
