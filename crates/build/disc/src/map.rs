//! A game's disc map: what it reads next from each part of its discs,
//! learned from play, so that a player can load ahead of it. It is only
//! hints: a wrong one can slow a game, never break it.
//!
//! Parts are blocks of sectors rather than the format's chunks, so a map
//! outlives a repack. For each block it counts what was read after it.

use crate::Index;
use hoist_util::json::{self, Value};
use hoist_util::sha1;
use std::collections::BTreeMap;

/// Format of what a player records of a game's reads.
pub const READS_FORMAT: &str = "hoist-reads-1";
/// Format of a map.
pub const MAP_FORMAT: &str = "hoist-discmap-1";
/// Sectors to a block.
pub const BLOCK: u32 = 64;

/// A block: its disc, and its number on it.
type Place = (u32, u32);
/// What was read next, and how many times.
type Next = BTreeMap<Place, u32>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Map {
    console: String,
    sha1: String,
    /// The recordings in it, by their digests: each is counted once.
    sessions: Vec<String>,
    /// What games read first.
    first: Next,
    next: BTreeMap<Place, Next>,
}

/// What a recording did to a map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    Yes,
    /// The map has it.
    Before,
    /// It is another game's, or no recording.
    Other,
}

impl Map {
    pub fn new(index: &Index) -> Map {
        Map {
            console: index.console.clone(),
            sha1: index.sha1.clone(),
            sessions: Vec::new(),
            first: Next::new(),
            next: BTreeMap::new(),
        }
    }

    /// How many recordings it has.
    pub fn sessions(&self) -> usize {
        self.sessions.len()
    }

    /// How many blocks it knows.
    pub fn blocks(&self) -> usize {
        self.next.len()
    }

    /// Count what the recording `text` read. A damaged one is an error, and
    /// leaves the map as it was.
    pub fn add(&mut self, text: &str, index: &Index) -> Result<Added, String> {
        let doc = json::parse(text)?;
        let has = |k: &str, wanted: &str| doc.get(k).and_then(Value::as_str) == Some(wanted);
        if !has("format", READS_FORMAT) || !has("sha1", &self.sha1) {
            return Ok(Added::Other);
        }
        let session = sha1::hex_digest(text.as_bytes())[..16].to_string();
        if self.sessions.contains(&session) {
            return Ok(Added::Before);
        }
        let runs = doc.get("runs").and_then(Value::as_array).ok_or("no runs")?;
        let runs = runs
            .iter()
            .map(|r| run(r, index).ok_or_else(|| format!("not a run of this game's sectors: {r}")))
            .collect::<Result<Vec<_>, _>>()?;
        let mut last = None;
        for (disc, first, end) in runs {
            for block in first / BLOCK..end.div_ceil(BLOCK) {
                let place = (disc, block);
                if last == Some(place) {
                    continue;
                }
                let next = match last {
                    None => &mut self.first,
                    Some(last) => self.next.entry(last).or_default(),
                };
                let times = next.entry(place).or_default();
                *times = times.saturating_add(1);
                last = Some(place);
            }
        }
        self.sessions.push(session);
        Ok(Added::Yes)
    }

    /// The map in `text`, which must be of the game `index` is of.
    pub fn read(text: &str, index: &Index) -> Result<Map, String> {
        let doc = json::parse(text)?;
        let has = |k: &str, wanted: &str| doc.get(k).and_then(Value::as_str) == Some(wanted);
        if !has("format", MAP_FORMAT)
            || doc.get("block").and_then(Value::as_u64) != Some(BLOCK.into())
        {
            return Err("not a disc map this hoist knows".into());
        }
        if !has("sha1", &index.sha1) {
            return Err("another game's, or another version's".into());
        }
        Map::parse(&doc, index).ok_or("the map is damaged".into())
    }

    fn parse(doc: &Value, index: &Index) -> Option<Map> {
        let place = |disc: &Value, block: &Value| {
            let disc = disc.as_u64()?;
            let sectors = index.discs.get(usize::try_from(disc).ok()?)?.sectors;
            let block = u32::try_from(block.as_u64()?).ok()?;
            (block < sectors.div_ceil(BLOCK)).then_some((disc as u32, block))
        };
        let next = |v: &Value| -> Option<Next> {
            let each = v.as_array()?.iter().map(|n| match n.as_array()? {
                [disc, block, times] => {
                    Some((place(disc, block)?, times.as_u64()?.try_into().ok()?))
                }
                _ => None,
            });
            each.collect()
        };
        let sessions = doc.get("sessions")?.as_array()?.iter();
        let each = doc.get("next")?.as_array()?.iter();
        Some(Map {
            sessions: sessions
                .map(|s| s.as_str().map(String::from))
                .collect::<Option<_>>()?,
            first: next(doc.get("first")?)?,
            next: each
                .map(|n| match n.as_array()? {
                    [disc, block, after] => Some((place(disc, block)?, next(after)?)),
                    _ => None,
                })
                .collect::<Option<_>>()?,
            ..Map::new(index)
        })
    }

    pub fn write(&self) -> String {
        let next = |next: &Next| {
            let each = next.iter();
            Value::Array(
                each.map(|(&(disc, block), &times)| vec![disc, block, times].into())
                    .collect(),
            )
        };
        let after = self.next.iter().map(|(&(disc, block), after)| {
            Value::Array(vec![disc.into(), block.into(), next(after)])
        });
        let doc = Value::object([
            ("format", MAP_FORMAT.into()),
            ("console", self.console.as_str().into()),
            ("sha1", self.sha1.as_str().into()),
            ("block", BLOCK.into()),
            ("sessions", self.sessions.clone().into()),
            ("first", next(&self.first)),
            ("next", Value::Array(after.collect())),
        ]);
        format!("{doc}\n")
    }
}

/// A recording's `[frame, disc, first, count]`, as the disc, the first
/// sector and the one after the last.
fn run(v: &Value, index: &Index) -> Option<(u32, u32, u32)> {
    let [_, disc, first, count] = v.as_array()? else {
        return None;
    };
    let sectors = index
        .discs
        .get(usize::try_from(disc.as_u64()?).ok()?)?
        .sectors;
    let first = u32::try_from(first.as_u64()?).ok()?;
    let end = first.checked_add(u32::try_from(count.as_u64()?).ok()?)?;
    (first < end && end <= sectors).then_some((disc.as_u64()? as u32, first, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Packed;

    fn index() -> Index {
        let disc = |sectors| Packed {
            sector_size: 2352,
            sectors,
            files: vec![],
            chunks: vec![],
        };
        Index {
            console: "ps1".into(),
            sha1: "ab".into(),
            files: vec![],
            discs: vec![disc(1000), disc(500)],
        }
    }

    fn reads(sha1: &str, runs: &str) -> String {
        format!(r#"{{"format":"hoist-reads-1","sha1":"{sha1}","runs":{runs}}}"#)
    }

    #[test]
    fn counts_what_follows() {
        let index = index();
        let mut map = Map::new(&index);
        // Two sessions the same until block 2, and one that changes discs.
        let a = reads("ab", "[[5,0,4,16],[9,0,20,130],[30,0,640,64]]");
        let b = reads("ab", "[[5,0,4,16],[9,0,20,130],[30,1,499,1]]");
        assert_eq!(map.add(&a, &index), Ok(Added::Yes));
        assert_eq!(map.add(&b, &index), Ok(Added::Yes));
        assert_eq!(map.first, Next::from([((0, 0), 2)]));
        assert_eq!(map.next[&(0, 0)], Next::from([((0, 1), 2)]));
        assert_eq!(map.next[&(0, 1)], Next::from([((0, 2), 2)]));
        assert_eq!(map.next[&(0, 2)], Next::from([((0, 10), 1), ((1, 7), 1)]));
        // Each counts once.
        assert_eq!(map.add(&a, &index), Ok(Added::Before));
        assert_eq!((map.sessions(), map.blocks()), (2, 3));
        assert_eq!(Map::read(&map.write(), &index), Ok(map));
    }

    #[test]
    fn refuses_what_is_not_this_games() {
        let index = index();
        let mut map = Map::new(&index);
        assert_eq!(map.add(&reads("cd", "[]"), &index), Ok(Added::Other));
        assert_eq!(map.add("{}", &index), Ok(Added::Other));
        for bad in [
            "[[0,0,999,2]]",
            "[[0,2,0,1]]",
            "[[0,0,1,0]]",
            "[[0,0,-1,4]]",
            "[[0,0,1]]",
            "7",
        ] {
            // Its good runs aren't counted either.
            let bad = bad.replacen('[', "[[0,0,0,1],", 1);
            assert!(map.add(&reads("ab", &bad), &index).is_err(), "{bad}");
        }
        assert_eq!(map, Map::new(&index));
        let text = map.write();
        assert!(Map::read(&text.replace("ab", "cd"), &index).is_err());
        assert!(Map::read(&text.replace("map-1", "map-2"), &index).is_err());
        let outside = text.replace(r#""first":[]"#, r#""first":[[0,16,1]]"#);
        assert!(outside != text && Map::read(&outside, &index).is_err());
    }
}
