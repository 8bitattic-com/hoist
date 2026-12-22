//! The files the test host, game modules and builds pass between them:
//! misses (code a module ran through its interpreter, and the pages of RAM
//! it ran from). The host saves them into
//! `recordings/<console>/<library id>/`, and `hoist build` learns from them.

use crate::Loc;
use hoist_util::base64;
use hoist_util::json::Value;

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
    use hoist_util::json;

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
