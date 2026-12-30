//! `hoist-labels`: which ROM a game is, and where its code is, in one text
//! format for every console.
//!
//! A game's library has one such file: which ROM it is, notes from
//! its header, and every location known to hold code. Locations come from a
//! disassembly (converted into this format once, outside hoist) or from
//! play.
//!
//! ```text
//! # hoist-labels 1
//! # platform gb
//! # code labels converted from the disassembly at https://github.com/pret/pokeyellow
//! title Pokemon - Yellow Version - Special Pikachu Edition (USA, Europe) (CGB+SGB Enhanced)
//! game sha1=cc7d03262ebfaf2f06772c1a480c7d9d5f4a38e1 size=1048576
//! note Title: POKEMON YELLOW
//! code 01:4bbf
//! code 1f:44ce from=play
//! ```
//!
//! - The first line is `# hoist-labels 1` (the version). Other lines
//!   starting with `#` are comments; `# platform <name>` says which console
//!   the file is for.
//! - `title <text>` is the game's name: the ROM's file name when it was
//!   first learned from.
//! - `game sha1=<hex> [size=<bytes>]` says which exact ROM the file
//!   describes: the SHA-1 and size of the game's own bytes.
//! - `bios sha1=<hex>` is the BIOS it was last learned with, on consoles
//!   that need one: labels in a BIOS are of that one.
//! - `note <text>` lines describe the ROM's header, for people reading the
//!   file.
//! - `code <space>:<address>` marks where an instruction starts. Both are
//!   hex; the space is the ROM bank on the Game Boy, NES, Master System
//!   and Mega Drive, on the Super NES the CPU mode the code runs in, with
//!   the bank in the address, and `00` for the PlayStation's BIOS and the
//!   Game Boy Advance's BIOS and ROM. A Game Boy Advance address is odd
//!   for Thumb code. `ffff` is RAM, on every console.
//!   `from=play` marks code learned from play.

use hoist_core::Loc;
use std::fmt::Write as _;

pub const HEADER: &str = "# hoist-labels 1";

/// Where an instruction starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label {
    pub loc: Loc,
    /// Learned from play (`from=play`) rather than taken from a disassembly.
    pub learned: bool,
}

/// Which exact ROM a file describes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    /// SHA-1 of the game's own bytes, lowercase hex.
    pub sha1: String,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LabelFile {
    pub platform: Option<String>,
    /// Comment lines written after the header (without the leading `# `).
    pub comments: Vec<String>,
    pub title: Option<String>,
    pub game: Option<Game>,
    /// SHA-1 of the BIOS it was last learned with, lowercase hex.
    pub bios: Option<String>,
    pub notes: Vec<String>,
    pub labels: Vec<Label>,
}

/// A file cut short could end in part of a location, so its last line needs
/// its end.
pub fn parse(text: &str) -> Result<LabelFile, String> {
    let mut file = LabelFile::default();
    let mut lines = text.lines().enumerate();
    match lines.by_ref().find(|(_, l)| !l.trim().is_empty()) {
        Some((_, l)) if l.trim() == HEADER => {}
        Some((_, l)) if l.trim().starts_with("# hoist-labels") => {
            return Err(format!("unsupported version: {}", l.trim()));
        }
        _ => return Err(format!("not a labels file (first line must be `{HEADER}`)")),
    }
    if !text.ends_with('\n') {
        return Err("cut short: its last line has no end".into());
    }
    for (n, raw) in lines {
        let err = |m: &str| format!("line {}: {m}: {raw}", n + 1);
        let line = raw.trim();
        if let Some(c) = line.strip_prefix('#') {
            let c = c.trim();
            match c.strip_prefix("platform ") {
                Some(p) => file.platform = Some(p.trim().to_string()),
                None => file.comments.push(c.to_string()),
            }
            continue;
        }
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim();
        match word {
            "" => {}
            "code" => {
                let mut words = rest.split_whitespace();
                let at = words.next().ok_or_else(|| err("missing location"))?;
                let loc = Loc::parse(at)
                    .ok_or_else(|| err("bad location (want space:address in hex)"))?;
                let learned = match (words.next(), words.next()) {
                    (None, _) => false,
                    (Some("from=play"), None) => true,
                    _ => return Err(err("a code line takes only from=play")),
                };
                file.labels.push(Label { loc, learned });
            }
            "title" if !rest.is_empty() => file.title = Some(rest.to_string()),
            "note" => file.notes.push(rest.to_string()),
            "bios" => match rest.split_once('=') {
                Some(("sha1", v)) => file.bios = Some(v.to_ascii_lowercase()),
                _ => return Err(err("bios takes sha1=")),
            },
            "game" => {
                let mut sha1 = None;
                let mut size = None;
                for w in rest.split_whitespace() {
                    match w.split_once('=') {
                        Some(("sha1", v)) => sha1 = Some(v.to_ascii_lowercase()),
                        Some(("size", v)) => size = Some(v.parse().map_err(|_| err("bad size"))?),
                        _ => return Err(err("game takes sha1= and size=")),
                    }
                }
                file.game = Some(Game {
                    sha1: sha1.ok_or_else(|| err("game needs sha1="))?,
                    size,
                });
            }
            _ => return Err(err("expected title, game, bios, note or code")),
        }
    }
    Ok(file)
}

pub fn write(file: &LabelFile) -> String {
    let mut s = String::from(HEADER);
    s.push('\n');
    if let Some(p) = &file.platform {
        let _ = writeln!(s, "# platform {p}");
    }
    for c in &file.comments {
        let _ = writeln!(s, "# {c}");
    }
    if let Some(t) = &file.title {
        let _ = writeln!(s, "title {t}");
    }
    if let Some(g) = &file.game {
        let _ = write!(s, "game sha1={}", g.sha1);
        if let Some(n) = g.size {
            let _ = write!(s, " size={n}");
        }
        s.push('\n');
    }
    if let Some(sha1) = &file.bios {
        let _ = writeln!(s, "bios sha1={sha1}");
    }
    for n in &file.notes {
        let _ = writeln!(s, "note {n}");
    }
    for l in &file.labels {
        let _ = write!(s, "code {}", l.loc);
        if l.learned {
            s.push_str(" from=play");
        }
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let text = "# hoist-labels 1\n# platform gb\n# from the disassembly\n\
                    title Legend of Zelda, The (USA)\ngame sha1=ab12 size=3\nbios sha1=cd34\nnote Title: ZELDA\n\
                    code 00:0150\ncode 1f:44ce from=play\n";
        let f = parse(text).unwrap();
        assert_eq!(f.platform.as_deref(), Some("gb"));
        assert_eq!(f.comments, ["from the disassembly"]);
        assert_eq!(f.title.as_deref(), Some("Legend of Zelda, The (USA)"));
        assert_eq!(f.game.as_ref().unwrap().sha1, "ab12");
        assert_eq!(f.bios.as_deref(), Some("cd34"));
        assert_eq!(f.notes, ["Title: ZELDA"]);
        let at = |space, addr| Loc { space, addr };
        assert_eq!(
            f.labels,
            [
                Label {
                    loc: at(0, 0x150),
                    learned: false
                },
                Label {
                    loc: at(0x1f, 0x44ce),
                    learned: true
                },
            ]
        );
        assert_eq!(write(&f), text);
    }

    #[test]
    fn rejects_other_files() {
        assert!(parse("01:4000 Foo\n").is_err());
        assert!(parse("# hoist-labels 2\n").is_err());
        assert!(parse("# hoist-labels 1\ncode zz:1\n").is_err());
        assert!(parse("# hoist-labels 1\ncode 01:4000\ncode 01:4").is_err());
        assert!(parse("# hoist-labels 1\ncode 01:4000 Main\n").is_err());
        assert!(parse("# hoist-labels 1\ndata 01:4000\n").is_err());
        assert!(parse("# hoist-labels 1\ngame id=x sha1=ab\n").is_err());
    }
}
