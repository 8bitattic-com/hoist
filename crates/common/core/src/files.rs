//! The files the test host, game modules and builds pass between them:
//! recordings of play, and misses (code a module ran through its
//! interpreter). The host saves both into
//! `recordings/<console>/<library id>/`, and `hoist build` learns from them.

use crate::Loc;
use hoist_util::base64;
use hoist_util::json::{self, Value};

/// Format of the test host's recordings.
pub const RECORDING_FORMAT: &str = "hoist-inputs-1";

/// Format of a module's `hoist_misses` document.
pub const MISSES_FORMAT: &str = "hoist-misses-1";

/// Which game a file is for: its `console` and `title` fields.
pub fn game_of(doc: &Value) -> (&str, &str) {
    let field = |k: &str| doc.get(k).and_then(Value::as_str).unwrap_or_default();
    (field("console"), field("title"))
}

/// The `format` field of a file.
pub fn format_of(doc: &Value) -> &str {
    doc.get("format")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// A recording from the test host: port 0's buttons from power-on, as
/// `(frame, button mask)` changes, its axes as `(frame, axis, value)`
/// changes, disc changes, the save memory at the start, and how many
/// frames it lasts.
#[derive(Debug)]
pub struct Recording {
    pub inputs: Vec<(u32, u32)>,
    /// Absent from recordings of games without axes; every axis starts at 0.
    pub axes: Vec<(u32, u32, i32)>,
    /// Disc changes, before the frame: `(frame, disc)` as
    /// [`crate::GameCore::media_insert`] takes them, with -1 (`None`) for
    /// the lid left open. Play starts with the first disc in.
    pub media: Vec<(u32, Option<u32>)>,
    pub save: Option<Vec<u8>>,
    pub frames: u32,
}

impl Recording {
    /// Parse one saved by the test host.
    pub fn parse(text: &str) -> Result<Recording, String> {
        Recording::from_json(&json::parse(text)?)
    }

    /// A recording from its parsed JSON.
    pub fn from_json(doc: &Value) -> Result<Recording, String> {
        match format_of(doc) {
            RECORDING_FORMAT => {}
            f => return Err(format!("not a recording (format {f:?})")),
        }
        let inputs = doc
            .get("inputs")
            .and_then(Value::as_array)
            .ok_or("no inputs")?
            .iter()
            .map(|pair| match pair.as_array() {
                Some([frame, mask]) => Some((
                    u32::try_from(frame.as_u64()?).ok()?,
                    u32::try_from(mask.as_u64()?).ok()?,
                )),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .ok_or("inputs must be [frame, buttons] pairs")?;
        let axes = match doc.get("axes") {
            None => Vec::new(),
            Some(a) => a
                .as_array()
                .ok_or("axes must be a list")?
                .iter()
                .map(|t| match t.as_array() {
                    Some([frame, axis, value]) => Some((
                        u32::try_from(frame.as_u64()?).ok()?,
                        u32::try_from(axis.as_u64()?).ok()?,
                        value
                            .as_f64()
                            .filter(|v| v.fract() == 0.0 && v.abs() <= i32::MAX as f64)?
                            as i32,
                    )),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
                .ok_or("axes must be [frame, axis, value] triples")?,
        };
        let media = match doc.get("media") {
            None => Vec::new(),
            Some(m) => m
                .as_array()
                .ok_or("media must be a list")?
                .iter()
                .map(|pair| match pair.as_array() {
                    Some([frame, disc]) => Some((
                        u32::try_from(frame.as_u64()?).ok()?,
                        match disc.as_f64()? {
                            -1.0 => None,
                            _ => Some(u32::try_from(disc.as_u64()?).ok()?),
                        },
                    )),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
                .ok_or("media must be [frame, disc] pairs")?,
        };
        let save = match doc.get("save").and_then(Value::as_str) {
            Some(s) => Some(base64::decode(s).ok_or("save is not base64")?),
            None => None,
        };
        let frames = doc
            .get("frames")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("no frames")?;
        Ok(Recording {
            inputs,
            axes,
            media,
            save,
            frames,
        })
    }

    /// The buttons held on each frame, asked for in order.
    pub fn replay(&self) -> impl FnMut(u32) -> u32 + '_ {
        let inputs = &self.inputs;
        let (mut held, mut next) = (0u32, 0usize);
        move |f| {
            while next < inputs.len() && inputs[next].0 <= f {
                held = inputs[next].1;
                next += 1;
            }
            held
        }
    }

    /// The axis changes to apply before each frame, asked for in order, as
    /// `(frame, axis, value)`.
    pub fn replay_axes<'a>(&'a self) -> impl FnMut(u32) -> &'a [(u32, u32, i32)] + 'a {
        let axes = &self.axes;
        let mut next = 0usize;
        move |f| {
            let start = next;
            while next < axes.len() && axes[next].0 <= f {
                next += 1;
            }
            &axes[start..next]
        }
    }

    /// The disc changes to make before each frame, asked for in order.
    pub fn replay_media<'a>(&'a self) -> impl FnMut(u32) -> &'a [(u32, Option<u32>)] + 'a {
        let media = &self.media;
        let mut next = 0usize;
        move |f| {
            let start = next;
            while next < media.len() && media[next].0 <= f {
                next += 1;
            }
            &media[start..next]
        }
    }
}

/// A page of RAM that held code a module ran through its interpreter, as it
/// was then: a build compiles the code from these bytes without replaying
/// play to get them back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodePage {
    /// The page's first address, as the CPU ran it.
    pub addr: u32,
    pub bytes: Vec<u8>,
    /// The instructions run from it while it held these bytes.
    pub ran: Vec<u32>,
}

/// A misses document: which game, every location the module ran through
/// its interpreter, and the pages of RAM code it ran from, for consoles
/// that keep them (`None` for the others).
pub fn write_misses(
    console: &str,
    title: &str,
    locations: &[Loc],
    pages: Option<&[CodePage]>,
) -> String {
    let hex = |a: &u32| format!("{a:08x}");
    let locations: Vec<String> = locations.iter().map(Loc::to_string).collect();
    let mut fields = vec![
        ("format", MISSES_FORMAT.into()),
        ("console", console.into()),
        ("title", title.into()),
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
/// without them.
pub fn read_miss_pages(doc: &Value) -> Result<Vec<CodePage>, String> {
    let Some(pages) = doc.get("pages") else {
        return Ok(Vec::new());
    };
    let hex = |v: &Value| {
        v.as_str()
            .and_then(|s| u32::from_str_radix(s, 16).ok())
            .ok_or_else(|| format!("bad address {v}"))
    };
    pages
        .as_array()
        .ok_or("pages is not a list")?
        .iter()
        .map(|p| {
            Ok(CodePage {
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
            })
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

    #[test]
    fn parses_recording() {
        // As the test host writes one: `save` is null without save memory.
        let json = r#"{"format":"hoist-inputs-1","console":"gb","title":"T","frames":300,
            "save":"AAEC/w==","inputs":[[0,0],[120,16],[130,0]],"axes":[[5,1,-32767]],
            "media":[[200,1],[250,-1]],"issues":[{"kind":"ram","detail":"\"inputs\""}]}"#;
        let r = Recording::parse(json).unwrap();
        assert_eq!(r.inputs, vec![(0, 0), (120, 16), (130, 0)]);
        assert_eq!(r.axes, vec![(5, 1, -32767)]);
        assert_eq!(r.media, vec![(200, Some(1)), (250, None)]);
        assert_eq!(r.save.unwrap(), vec![0, 1, 2, 255]);
        assert_eq!(r.frames, 300);
        assert_eq!(game_of(&json::parse(json).unwrap()), ("gb", "T"));
        let r =
            Recording::parse(r#"{"format":"hoist-inputs-1","frames":2,"save":null,"inputs":[]}"#);
        let r = r.unwrap();
        assert!(r.save.is_none() && r.axes.is_empty() && r.media.is_empty());
        for bad in [
            r#"{"format":"hoist-inputs-1","frames":2,"inputs":[[1]]}"#,
            r#"{"format":"hoist-inputs-1","inputs":[]}"#,
            r#"{"format":"hoist-inputs-1","frames":2,"inputs":[],"axes":[[1,0]]}"#,
            r#"{"format":"hoist-inputs-1","frames":2,"inputs":[],"media":[[1,-2]]}"#,
            r#"{"format":"hoist-misses-1","frames":2,"inputs":[]}"#,
        ] {
            assert!(Recording::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn replays_button_changes() {
        let r = Recording {
            inputs: vec![(0, 0), (2, 16), (4, 0)],
            axes: vec![(0, 1, 5), (3, 0, -7), (3, 1, 0)],
            media: vec![(4, Some(1))],
            save: None,
            frames: 6,
        };
        let mut at = r.replay();
        let held: Vec<u32> = (0..6).map(&mut at).collect();
        assert_eq!(held, vec![0, 0, 16, 16, 0, 0]);
        let mut axes = r.replay_axes();
        let changes: Vec<usize> = (0..6).map(|f| axes(f).len()).collect();
        assert_eq!(changes, vec![1, 0, 0, 2, 0, 0]);
        let mut media = r.replay_media();
        let changes: Vec<usize> = (0..6).map(|f| media(f).len()).collect();
        assert_eq!(changes, vec![0, 0, 0, 0, 1, 0]);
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
        let doc = json::parse(&write_misses("gb", "T", &locs, None)).unwrap();
        assert_eq!(game_of(&doc), ("gb", "T"));
        assert_eq!(read_misses(&doc).unwrap(), locs);
        assert_eq!(read_miss_pages(&doc).unwrap(), []);
        let pages = [CodePage {
            addr: 0x8002_9000,
            bytes: vec![1, 2, 3, 4, 5],
            ran: vec![0x8002_9dc8],
        }];
        let doc = json::parse(&write_misses("ps1", "T", &locs, Some(&pages))).unwrap();
        assert_eq!(read_misses(&doc).unwrap(), locs);
        assert_eq!(read_miss_pages(&doc).unwrap(), pages);
        assert!(read_misses(&json::parse(r#"{"format":"x"}"#).unwrap()).is_err());
    }
}
