//! The files the test host, game modules and builds pass between them:
//! misses (code a module ran through its interpreter, and the pages of RAM
//! it ran from). The host saves them into
//! `recordings/<console>/<library id>/`, and `hoist build` learns from them.

use crate::{Loc, RAM_SPACE};
use hoist_util::base64;
use hoist_util::json::Value;
use std::collections::HashMap;

/// Format of a module's `hoist_misses` document.
pub const MISSES_FORMAT: &str = "hoist-misses-1";

/// Most bytes of a misses file a build reads, about ten times what browsers
/// store for a page.
pub const MAX_FILE: u64 = 64 << 20;
/// Most pages one has: four times what a module keeps, as the test host
/// gathers several runs' in a file.
const MAX_PAGES: usize = 4 * 4096;
/// Most copies of one page it has: eight times what a module keeps.
const MAX_COPIES: usize = 8 * 32;
/// The longest page, with the word some have after it.
const MAX_PAGE: usize = 4096 + 4;

/// Which game a file is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Game<'a> {
    pub console: &'a str,
    /// For people: games can share one.
    pub title: &'a str,
    /// The ROM's SHA-1, as the library has it, which says which game it is.
    pub sha1: &'a str,
}

impl std::fmt::Display for Game<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({}, SHA-1 {})", self.title, self.console, self.sha1)
    }
}

/// A file's `console`, `title` and `sha1` fields.
pub fn game_of(doc: &Value) -> Game<'_> {
    let field = |k: &str| doc.get(k).and_then(Value::as_str).unwrap_or_default();
    Game {
        console: field("console"),
        title: field("title"),
        sha1: field("sha1"),
    }
}

/// The `format` field of a file.
pub fn format_of(doc: &Value) -> &str {
    doc.get("format")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// A page of RAM that held code a module ran through its interpreter, as it
/// was then: a build compiles the code from these bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodePage {
    /// The page's first address, as the CPU ran it.
    pub addr: u32,
    pub bytes: Vec<u8>,
    /// The instructions run from it while it held these bytes.
    pub ran: Vec<u32>,
}

impl CodePage {
    /// Where the page is, and each instruction run from it, without the
    /// mode it ran in.
    pub fn places(&self) -> impl Iterator<Item = Loc> {
        let offsets = self.ran.iter().map(|&a| self.offset(a));
        std::iter::once(0).chain(offsets).map(|n| Loc {
            space: RAM_SPACE,
            addr: self.addr.saturating_add(n),
        })
    }

    /// How far into the page an address in `ran` is. Its top 8 bits can
    /// hold the mode the code ran in, on consoles with 24-bit addresses.
    fn offset(&self, ran: u32) -> u32 {
        ran.wrapping_sub(self.addr) & 0xFF_FFFF
    }
}

/// A misses document: which game, every location the module ran through
/// its interpreter, and the pages of RAM code it ran from, for consoles
/// that keep them (`None` for the others).
pub fn write_misses(game: Game, locations: &[Loc], pages: Option<&[CodePage]>) -> String {
    let hex = |a: &u32| format!("{a:08x}");
    let locations: Vec<String> = locations.iter().map(Loc::to_string).collect();
    let mut fields = vec![
        ("format", MISSES_FORMAT.into()),
        ("console", game.console.into()),
        ("title", game.title.into()),
        ("sha1", game.sha1.into()),
        ("locations", locations.into()),
    ];
    if let Some(pages) = pages {
        let pages = pages.iter().map(|p| {
            Value::object([
                ("addr", hex(&p.addr).into()),
                ("bytes", base64::encode(&p.bytes).into()),
                ("ran", p.ran.iter().map(hex).collect::<Vec<String>>().into()),
            ])
        });
        fields.push(("pages", Value::Array(pages.collect())));
    }
    Value::object(fields).to_string()
}

/// The pages of RAM code in a parsed misses document; none in one written
/// without them. Anything no module writes is an error, as builds work on
/// what the pages say.
pub fn read_miss_pages(doc: &Value) -> Result<Vec<CodePage>, String> {
    let Some(pages) = doc.get("pages") else {
        return Ok(Vec::new());
    };
    let hex = |v: &Value| {
        v.as_str()
            .and_then(|s| u32::from_str_radix(s, 16).ok())
            .ok_or_else(|| format!("bad address {v}"))
    };
    let pages = pages.as_array().ok_or("pages is not a list")?;
    if pages.len() > MAX_PAGES {
        return Err(format!("{} pages, over {MAX_PAGES}", pages.len()));
    }
    let mut copies: HashMap<u32, usize> = HashMap::new();
    pages
        .iter()
        .map(|p| {
            let page = CodePage {
                addr: hex(p.get("addr").ok_or("a page without addr")?)?,
                bytes: p
                    .get("bytes")
                    .and_then(Value::as_str)
                    .and_then(base64::decode)
                    .ok_or("a page without bytes")?,
                ran: p
                    .get("ran")
                    .and_then(Value::as_array)
                    .ok_or("a page without ran")?
                    .iter()
                    .map(hex)
                    .collect::<Result<_, _>>()?,
            };
            let CodePage { addr, bytes, ran } = &page;
            if addr & 0xFF != 0 || !(4..=MAX_PAGE).contains(&bytes.len()) {
                return Err(format!("bad page of {} bytes at {addr:08x}", bytes.len()));
            }
            let outside = |a: &&u32| page.offset(**a) as usize >= bytes.len();
            if let Some(a) = ran.iter().find(outside) {
                return Err(format!("{a:08x} is not in the page at {addr:08x}"));
            }
            let n = copies.entry(*addr).or_default();
            *n += 1;
            if *n > MAX_COPIES {
                return Err(format!(
                    "over {MAX_COPIES} copies of the page at {addr:08x}"
                ));
            }
            Ok(page)
        })
        .collect()
}

/// The locations in a parsed misses document.
pub fn read_misses(doc: &Value) -> Result<Vec<Loc>, String> {
    match format_of(doc) {
        MISSES_FORMAT => {}
        f => return Err(format!("not a misses file (format {f:?})")),
    }
    doc.get("locations")
        .and_then(Value::as_array)
        .ok_or("no locations")?
        .iter()
        .map(|l| {
            l.as_str()
                .and_then(Loc::parse)
                .ok_or_else(|| format!("bad location {l}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_util::json;

    fn game(console: &'static str) -> Game<'static> {
        Game {
            console,
            title: "T",
            sha1: "abc",
        }
    }

    #[test]
    fn misses_round_trip() {
        let locs = [
            Loc {
                space: 0,
                addr: 0x150,
            },
            Loc {
                space: crate::RAM_SPACE,
                addr: 0xff80,
            },
        ];
        let doc = json::parse(&write_misses(game("gb"), &locs, None)).unwrap();
        assert_eq!(game_of(&doc), game("gb"));
        assert_eq!(read_misses(&doc).unwrap(), locs);
        assert_eq!(read_miss_pages(&doc).unwrap(), []);
        let pages = [CodePage {
            addr: 0x8002_9000,
            bytes: vec![1, 2, 3, 4, 5],
            ran: vec![0x8002_9000],
        }];
        let doc = json::parse(&write_misses(game("ps1"), &locs, Some(&pages))).unwrap();
        assert_eq!(read_misses(&doc).unwrap(), locs);
        assert_eq!(read_miss_pages(&doc).unwrap(), pages);
        assert!(read_misses(&json::parse(r#"{"format":"x"}"#).unwrap()).is_err());
    }

    #[test]
    fn pages_no_module_writes_are_refused() {
        let page = |addr, len, ran: &[u32]| CodePage {
            addr,
            bytes: vec![0; len],
            ran: ran.to_vec(),
        };
        let read = |pages: &[CodePage]| {
            let text = write_misses(game("snes"), &[], Some(pages));
            read_miss_pages(&json::parse(&text).unwrap())
        };
        // Code that ran in mode 1, and the last instruction on a page.
        let good = page(0x7E_1000, 0x103, &[0x017E_1004, 0x7E_10FF]);
        let places: Vec<u32> = good.places().map(|l| l.addr).collect();
        assert_eq!(places, [0x7E_1000, 0x7E_1004, 0x7E_10FF]);
        assert_eq!(
            read(&vec![good.clone(); MAX_COPIES]).unwrap().len(),
            MAX_COPIES
        );
        for bad in [
            page(0x7E_1000, 0x103, &[0x7E_0FFF]),
            page(0x7E_1000, 0x103, &[0x7E_1103]),
            page(0x7E_1001, 0x103, &[]),
            page(0x7E_1000, 0, &[]),
            page(0x7E_1000, MAX_PAGE + 1, &[]),
        ] {
            assert!(read(std::slice::from_ref(&bad)).is_err(), "{bad:x?}");
        }
        assert!(read(&vec![good; MAX_COPIES + 1]).is_err());
        let many: Vec<_> = (0..=MAX_PAGES as u32)
            .map(|i| page(i << 8, 4, &[]))
            .collect();
        assert!(read(&many).is_err());
        assert!(read(&many[1..]).is_ok());
    }
}
