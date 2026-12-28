//! The files the test host, game modules and builds pass between them:
//! misses (code a module ran through its interpreter, and the pages of RAM
//! it ran from). `hoist learn` merges them into the library, which keeps the
//! pages in a file of the same format, and `hoist build` compiles from it.

use crate::pages::rewrites_itself;
use crate::{Loc, RAM_SPACE};
use hoist_util::base64;
use hoist_util::json::Value;
use std::collections::HashMap;

/// Format of a module's `hoist_misses` document.
pub const MISSES_FORMAT: &str = "hoist-misses-1";

/// Most bytes of a misses file that is read, about ten times what browsers
/// store for a page.
pub const MAX_FILE: u64 = 64 << 20;
/// Most pages one has: four times what a module keeps, as the test host
/// gathers several runs' in a file, and a library every run's.
const MAX_PAGES: usize = 4 * 4096;
/// Most copies of one page it has: eight times what a module keeps. Games
/// load many overlays at one address.
const MAX_COPIES: usize = 8 * 32;
/// Most versions a library takes of code that rewrites itself, which would
/// otherwise add some with every run until there is no room for other code.
/// Builds compile what stays the same in it, from fewer than these.
const MAX_REWRITTEN: usize = 16;
/// The most bytes an instruction has, on any console.
const LONGEST: usize = 10;
/// The longest page, with the word some have after it.
const MAX_PAGE: usize = 4096 + 4;

/// Which game a file is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Game<'a> {
    pub console: &'a str,
    /// For people: games can share one.
    pub title: &'a str,
    /// The ROM's SHA-1, as `hoist info` gives it, which says which game it is.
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

    /// Where in the page instructions ran from, in order.
    fn offsets(&self) -> Vec<usize> {
        let mut offsets: Vec<usize> = self.ran.iter().map(|&a| self.offset(a) as usize).collect();
        offsets.sort_unstable();
        offsets.dedup();
        offsets
    }

    /// The bytes of the instruction at offset `at`, when the next that ran
    /// is at `next`: as many as one can have, without its length. Thumb
    /// code's addresses are odd, but not where it is.
    fn code(&self, at: usize, next: Option<&usize>) -> Option<&[u8]> {
        let end = next.map_or(usize::MAX, |n| n & !1).min(at + LONGEST);
        self.bytes.get(at & !1..end.min(self.bytes.len()))
    }

    /// Of the instructions that ran in both, how many aren't the same, and
    /// how many there are.
    fn differ(&self, other: &CodePage) -> (usize, usize) {
        let (a, b) = (self.offsets(), other.offsets());
        let mut all: Vec<usize> = a.iter().chain(&b).copied().collect();
        all.sort_unstable();
        all.dedup();
        let (mut differ, mut both) = (0, 0);
        for (i, &at) in all.iter().enumerate() {
            if a.binary_search(&at).is_ok() && b.binary_search(&at).is_ok() {
                let next = all.get(i + 1);
                both += 1;
                differ += (self.code(at, next) != other.code(at, next)) as usize;
            }
        }
        (differ, both)
    }

    /// Add the instructions of `ran`, in order and each once. Returns how
    /// many are new.
    fn add_ran(&mut self, ran: &[u32]) -> usize {
        let before = self.ran.len();
        self.ran.extend(ran);
        self.ran.sort_unstable();
        self.ran.dedup();
        self.ran.len().saturating_sub(before)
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

/// What [`merge_pages`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Merged {
    /// New pages.
    pub pages: usize,
    /// New instructions, in new pages and old.
    pub instructions: usize,
    /// Pages there was no room for.
    pub left_out: usize,
    /// Pages not needed, of code that rewrites itself.
    pub rewritten: usize,
}

/// Add `new` to `pages`, each page with the same bytes at the same place
/// once. Pages over what a file may hold are left out, and so are more than a
/// few versions of code that rewrites itself: what such a page ran is noted
/// in the versions that have it too.
pub fn merge_pages(pages: &mut Vec<CodePage>, new: Vec<CodePage>) -> Merged {
    let mut at: HashMap<(u32, Vec<u8>), usize> = HashMap::new();
    let mut copies: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, p) in pages.iter().enumerate() {
        at.insert((p.addr, p.bytes.clone()), i);
        copies.entry(p.addr).or_default().push(i);
    }
    let mut merged = Merged::default();
    for p in new {
        let i = match at.get(&(p.addr, p.bytes.clone())) {
            Some(&i) => i,
            None => {
                let copies = copies.entry(p.addr).or_default();
                if versions(pages, copies, &p) >= MAX_REWRITTEN {
                    merged.rewritten += 1;
                    for &i in copies.iter() {
                        let ran = shared(&p, &pages[i]);
                        merged.instructions += pages[i].add_ran(&ran);
                    }
                    continue;
                }
                if copies.len() == MAX_COPIES || pages.len() == MAX_PAGES {
                    merged.left_out += 1;
                    continue;
                }
                merged.pages += 1;
                at.insert((p.addr, p.bytes.clone()), pages.len());
                copies.push(pages.len());
                pages.push(CodePage {
                    ran: Vec::new(),
                    ..p.clone()
                });
                pages.len() - 1
            }
        };
        merged.instructions += pages[i].add_ran(&p.ran);
    }
    merged
}

/// How many versions the `copies` in `pages` have of the code in `new`, if
/// it is code that rewrites itself, up to the most there may be.
fn versions(pages: &[CodePage], copies: &[usize], new: &CodePage) -> usize {
    if copies.len() < MAX_REWRITTEN {
        return 0;
    }
    let mut found: Vec<&CodePage> = Vec::new();
    for p in copies.iter().map(|&i| &pages[i]) {
        let (differ, both) = p.differ(new);
        // Copies can also differ in data alone.
        if rewrites_itself(differ, both) && found.iter().all(|f| f.differ(p).0 > 0) {
            found.push(p);
            if found.len() == MAX_REWRITTEN {
                break;
            }
        }
    }
    found.len()
}

/// What `new` ran that `page` has the same bytes of.
fn shared(new: &CodePage, page: &CodePage) -> Vec<u32> {
    let offsets = new.offsets();
    let same = |a: &&u32| {
        let at = new.offset(**a) as usize;
        let next = offsets.get(offsets.partition_point(|&o| o <= at));
        new.code(at, next) == page.code(at, next)
    };
    new.ran.iter().filter(same).copied().collect()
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
    fn pages_merge_by_their_bytes() {
        let page = |addr, byte, ran: &[u32]| CodePage {
            addr,
            bytes: vec![byte; 0x103],
            ran: ran.to_vec(),
        };
        let mut pages = vec![page(0xC000, 1, &[0xC004])];
        let new = vec![
            page(0xC000, 1, &[0xC008, 0xC004, 0xC000]), // two new instructions
            page(0xC000, 2, &[0xC004]),                 // other code there
            page(0xC100, 1, &[0xC100]),
        ];
        let merged = Merged {
            pages: 2,
            instructions: 4,
            ..Merged::default()
        };
        assert_eq!(merge_pages(&mut pages, new.clone()), merged);
        let all = [
            page(0xC000, 1, &[0xC000, 0xC004, 0xC008]),
            new[1].clone(),
            new[2].clone(),
        ];
        assert_eq!(pages, all);
        // Again, nothing is new.
        assert_eq!(merge_pages(&mut pages, new), Merged::default());
        assert_eq!(pages, all);
        // Code that always changes stops at what a file may hold.
        let many = (0..2 * MAX_COPIES as u32).map(|i| CodePage {
            addr: 0xC200,
            bytes: i.to_le_bytes().to_vec(),
            ran: vec![0xC200],
        });
        let merged = merge_pages(&mut pages, many.collect());
        assert_eq!((merged.pages, merged.left_out), (MAX_COPIES, MAX_COPIES));
        let text = write_misses(game("gb"), &[], Some(&pages));
        assert_eq!(
            read_miss_pages(&json::parse(&text).unwrap()).unwrap(),
            pages
        );
    }

    /// A counter in an instruction's operand, on a page of 64 that stay.
    #[test]
    fn code_that_rewrites_itself_leaves_room_for_other_code() {
        let base = 0x8001_0000;
        let page = |fill: u8, counter: u32, ran: std::ops::Range<u32>| {
            let mut bytes = vec![fill; 0x1000];
            bytes[16..20].copy_from_slice(&counter.to_le_bytes());
            CodePage {
                addr: base,
                bytes,
                ran: ran.map(|i| base + i * 4).collect(),
            }
        };
        let mut pages = Vec::new();
        let mut merged = Merged::default();
        for run in 0..20 {
            let new = (0..32).map(|i| page(1, 1000 + run * 32 + i, 0..64));
            merged = merge_pages(&mut pages, new.collect());
        }
        assert_eq!(pages.len(), MAX_REWRITTEN);
        assert_eq!((merged.rewritten, merged.left_out), (32, 0));
        // What a version that isn't kept ran is new in the ones that are,
        // but for the counter.
        let merged = merge_pages(&mut pages, vec![page(1, 7, 0..65)]);
        assert_eq!((merged.pages, merged.rewritten), (0, 1));
        assert_eq!(merged.instructions, MAX_REWRITTEN);
        assert!(pages.iter().all(|p| p.ran.len() == 65));
        // Overlays, however many, are other code.
        let overlays = (2..60).map(|fill| page(fill, 0, 0..64)).collect();
        assert_eq!(merge_pages(&mut pages, overlays).pages, 58);
        // So is the same code with other data after it, and then a change.
        let mut pages = Vec::new();
        let with_data = |data: u8, counter| {
            let mut p = page(1, counter, 0..64);
            p.bytes[0x800] = data;
            p
        };
        let new = (0..40).map(|data| with_data(data, 0)).collect();
        assert_eq!(merge_pages(&mut pages, new).pages, 40);
        assert_eq!(merge_pages(&mut pages, vec![with_data(0, 1)]).pages, 1);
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
