//! The files the test host, game modules and builds pass between them:
//! recordings of play, and misses (code a module ran through its
//! interpreter). The host saves both into `recordings/<library id>/`, and
//! `hoist build` learns from them.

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
/// `(frame, button mask)` changes, the save memory at the start, and how many
/// frames it lasts.
#[derive(Debug)]
pub struct Recording {
    pub inputs: Vec<(u32, u32)>,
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
}

/// A misses document: which game, and every location the module ran
/// through its interpreter.
pub fn write_misses(console: &str, title: &str, locations: &[Loc]) -> String {
    let locations: Vec<String> = locations.iter().map(Loc::to_string).collect();
    Value::object([
        ("format", MISSES_FORMAT.into()),
        ("console", console.into()),
        ("title", title.into()),
        ("locations", locations.into()),
    ])
    .to_string()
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
            "save":"AAEC/w==","inputs":[[0,0],[120,16],[130,0]],"issues":[{"kind":"ram","detail":"\"inputs\""}]}"#;
        let r = Recording::parse(json).unwrap();
        assert_eq!(r.inputs, vec![(0, 0), (120, 16), (130, 0)]);
        assert_eq!(r.save.unwrap(), vec![0, 1, 2, 255]);
        assert_eq!(r.frames, 300);
        assert_eq!(game_of(&json::parse(json).unwrap()), ("gb", "T"));
        let r =
            Recording::parse(r#"{"format":"hoist-inputs-1","frames":2,"save":null,"inputs":[]}"#);
        assert!(r.unwrap().save.is_none());
        for bad in [
            r#"{"format":"hoist-inputs-1","frames":2,"inputs":[[1]]}"#,
            r#"{"format":"hoist-inputs-1","inputs":[]}"#,
            r#"{"format":"hoist-misses-1","frames":2,"inputs":[]}"#,
        ] {
            assert!(Recording::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn replays_button_changes() {
        let r = Recording {
            inputs: vec![(0, 0), (2, 16), (4, 0)],
            save: None,
            frames: 6,
        };
        let mut at = r.replay();
        let held: Vec<u32> = (0..6).map(&mut at).collect();
        assert_eq!(held, vec![0, 0, 16, 16, 0, 0]);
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
        let doc = json::parse(&write_misses("gb", "T", &locs)).unwrap();
        assert_eq!(game_of(&doc), ("gb", "T"));
        assert_eq!(read_misses(&doc).unwrap(), locs);
        assert!(read_misses(&json::parse(r#"{"format":"x"}"#).unwrap()).is_err());
    }
}
