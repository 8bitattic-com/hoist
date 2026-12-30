//! A game's disc map: what it read next from each part of its discs, learned
//! from play, so that a player can load ahead of it. It is only hints: a
//! wrong one can slow a game, never break it.
//!
//! Parts are blocks of sectors rather than the format's chunks, so a map
//! outlives a repack. It says which blocks followed which in any play, not
//! how often: merging a recording again, or in another order, changes nothing.

use crate::Game;
use hoist_util::json::{self, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Format of what a player records of a game's reads.
pub const READS_FORMAT: &str = "hoist-reads-1";
/// Format of a map.
pub const MAP_FORMAT: &str = "hoist-discmap-2";
/// Sectors to a block.
pub const BLOCK: u32 = 64;

/// A block: its disc, and its number on it.
type Place = (u32, u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Map {
    console: String,
    sha1: String,
    /// How many sectors each disc has.
    sectors: Vec<u32>,
    /// What plays read first.
    first: BTreeSet<Place>,
    /// What they read after each block.
    next: BTreeMap<Place, BTreeSet<Place>>,
}

impl Map {
    /// One of `game` that knows nothing yet.
    pub fn new(game: &Game) -> Map {
        let sectors = |d: &crate::Disc| (d.image.len() / d.sector_size) as u32;
        Map {
            console: game.console.into(),
            sha1: game.sha1.into(),
            sectors: game.discs.iter().map(sectors).collect(),
            first: BTreeSet::new(),
            next: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.first.is_empty()
    }

    /// How many blocks it knows what follows.
    pub fn blocks(&self) -> usize {
        self.next.len()
    }

    /// Add what the parsed recording `doc`, which must be of this game, read.
    /// Returns whether any of it is new. A damaged one is an error, and
    /// leaves the map as it was.
    pub fn add(&mut self, doc: &Value) -> Result<bool, String> {
        let runs = doc.get("runs").and_then(Value::as_array).ok_or("no runs")?;
        let runs = runs
            .iter()
            .map(|r| {
                self.run(r)
                    .ok_or_else(|| format!("not a run of this game's sectors: {r}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut new = false;
        let mut last = None;
        for (disc, first, end) in runs {
            for block in first / BLOCK..end.div_ceil(BLOCK) {
                let place = (disc, block);
                if last == Some(place) {
                    continue;
                }
                new |= match last {
                    None => self.first.insert(place),
                    Some(last) => self.next.entry(last).or_default().insert(place),
                };
                last = Some(place);
            }
        }
        Ok(new)
    }

    /// A recording's `[frame, disc, first, count]`, as the disc, the first
    /// sector and the one after the last.
    fn run(&self, v: &Value) -> Option<(u32, u32, u32)> {
        let [_, disc, first, count] = v.as_array()? else {
            return None;
        };
        let disc = u32::try_from(disc.as_u64()?).ok()?;
        let first = u32::try_from(first.as_u64()?).ok()?;
        let end = first.checked_add(u32::try_from(count.as_u64()?).ok()?)?;
        (first < end && end <= *self.sectors.get(disc as usize)?).then_some((disc, first, end))
    }

    /// The map in `text`, which must be of `game`.
    pub fn read(text: &str, game: &Game) -> Result<Map, String> {
        let doc = json::parse(text)?;
        let field = |k: &str| doc.get(k).and_then(Value::as_str).unwrap_or_default();
        if field("format") != MAP_FORMAT
            || doc.get("block").and_then(Value::as_u64) != Some(BLOCK.into())
        {
            return Err(
                "not a disc map this hoist knows: delete it, and build with the recordings it was made from".into(),
            );
        }
        if !field("sha1").eq_ignore_ascii_case(game.sha1) {
            return Err("another game's, or another version's".into());
        }
        let mut map = Map::new(game);
        map.fill(&doc).ok_or("the map is damaged")?;
        Ok(map)
    }

    fn fill(&mut self, doc: &Value) -> Option<()> {
        let place = |disc: &Value, block: &Value| {
            let disc = u32::try_from(disc.as_u64()?).ok()?;
            let block = u32::try_from(block.as_u64()?).ok()?;
            let blocks = self.sectors.get(disc as usize)?.div_ceil(BLOCK);
            (block < blocks).then_some((disc, block))
        };
        let places = |v: &Value| -> Option<BTreeSet<Place>> {
            let each = v.as_array()?.iter().map(|p| match p.as_array()? {
                [disc, block] => place(disc, block),
                _ => None,
            });
            each.collect()
        };
        let first = places(doc.get("first")?)?;
        let next = doc.get("next")?.as_array()?.iter();
        let next = next
            .map(|n| match n.as_array()? {
                [disc, block, after] => Some((place(disc, block)?, places(after)?)),
                _ => None,
            })
            .collect::<Option<_>>()?;
        (self.first, self.next) = (first, next);
        Some(())
    }

    pub fn write(&self) -> String {
        let places = |places: &BTreeSet<Place>| {
            let each = places.iter();
            Value::Array(each.map(|&(d, b)| vec![d, b].into()).collect())
        };
        let next = self.next.iter().map(|(&(disc, block), after)| {
            Value::Array(vec![disc.into(), block.into(), places(after)])
        });
        let doc = Value::object([
            ("format", MAP_FORMAT.into()),
            ("console", self.console.as_str().into()),
            ("sha1", self.sha1.as_str().into()),
            ("block", BLOCK.into()),
            ("first", places(&self.first)),
            ("next", Value::Array(next.collect())),
        ]);
        format!("{doc}\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Disc;

    /// A game on discs of 1,000 and 500 sectors.
    fn with_game(test: impl FnOnce(&Game)) {
        let disc = |image| Disc {
            sector_size: 2,
            files: vec![],
            image,
            chunk: 64,
            about: Value::Null,
        };
        test(&Game {
            console: "ps1",
            name: "Game",
            sha1: "ab",
            discs: &[disc(&[0; 2000]), disc(&[0; 1000])],
        });
    }

    fn add(map: &mut Map, runs: &str) -> Result<bool, String> {
        map.add(&json::parse(&format!(r#"{{"runs":{runs}}}"#)).unwrap())
    }

    #[test]
    fn knows_what_follows() {
        with_game(|game| {
            let mut map = Map::new(game);
            assert!(map.is_empty());
            // Two plays the same until block 2, and one that changes discs.
            let a = "[[5,0,4,16],[9,0,20,130],[30,0,640,64]]";
            let b = "[[5,0,4,16],[9,0,20,130],[30,1,499,1]]";
            assert_eq!(add(&mut map, a), Ok(true));
            assert_eq!(add(&mut map, b), Ok(true));
            assert_eq!(map.first, BTreeSet::from([(0, 0)]));
            assert_eq!(map.next[&(0, 0)], BTreeSet::from([(0, 1)]));
            assert_eq!(map.next[&(0, 1)], BTreeSet::from([(0, 2)]));
            assert_eq!(map.next[&(0, 2)], BTreeSet::from([(0, 10), (1, 7)]));
            assert_eq!(map.blocks(), 3);
            // Again, or in another order, nothing is new.
            assert_eq!(add(&mut map, a), Ok(false));
            let mut other = Map::new(game);
            for runs in [b, a] {
                add(&mut other, runs).unwrap();
            }
            assert_eq!(map, other);
            assert_eq!(Map::read(&map.write(), game), Ok(map));
        });
    }

    #[test]
    fn refuses_what_is_not_this_games() {
        with_game(|game| {
            let mut map = Map::new(game);
            for bad in [
                "[[0,0,999,2]]",
                "[[0,2,0,1]]",
                "[[0,0,1,0]]",
                "[[0,0,-1,4]]",
                "[[0,0,1]]",
                "7",
            ] {
                // Its good runs aren't added either.
                let bad = bad.replacen('[', "[[0,0,0,1],", 1);
                assert!(add(&mut map, &bad).is_err(), "{bad}");
            }
            assert_eq!(map, Map::new(game));
            let text = map.write();
            assert!(Map::read(&text.replace("ab", "cd"), game).is_err());
            assert!(Map::read(&text.replace("map-2", "map-1"), game).is_err());
            let outside = text.replace(r#""first":[]"#, r#""first":[[0,16]]"#);
            assert!(outside != text && Map::read(&outside, game).is_err());
        });
    }
}
