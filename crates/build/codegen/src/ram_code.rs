//! Code in RAM compiled by pages, for the consoles whose modules check it
//! with [`hoist_core::ram_code`]: grouping what copies of a page showed into
//! variants, and the parts of `root.rs` that list them and pick one.

use hoist_core::ram_code::PAGE;
use hoist_ir::Inst;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// The index of the next page's first word.
const NEXT_PAGE: u16 = (PAGE / 4) as u16;

/// One page's code as one or more copies of it had it.
pub struct Variant {
    /// The page's address, as the CPU runs it.
    pub page: u32,
    /// Every word of its instructions, by index in the page.
    pub words: BTreeMap<u16, u32>,
    pub insts: BTreeMap<u32, Inst>,
    /// The copy first seen with it.
    image: usize,
}

/// The code found in one copy of a page.
pub struct Seen {
    /// Which copy.
    pub image: usize,
    pub words: BTreeMap<u16, u32>,
    pub insts: Vec<Inst>,
}

/// Group each page's code into variants: copies whose code agrees share
/// one, but for code that runs on to the next page (index 1024). `word` reads the word at an index in a page as a copy had it.
pub fn variants(
    pages: BTreeMap<u32, Vec<Seen>>,
    word: impl Fn(usize, u32, u16) -> Option<u32>,
) -> Vec<Variant> {
    let mut out: Vec<Variant> = Vec::new();
    for (page, copies) in pages {
        let first = out.len();
        for seen in copies {
            let holds = |image: usize, words: &BTreeMap<u16, u32>| {
                words.iter().all(|(&i, &w)| word(image, page, i) == Some(w))
            };
            // Code that depends on the next page stays apart from the rest.
            let crosses = |words: &BTreeMap<u16, u32>| words.contains_key(&NEXT_PAGE);
            let fits = |v: &Variant| {
                crosses(&v.words) == crosses(&seen.words)
                    && holds(seen.image, &v.words)
                    && holds(v.image, &seen.words)
            };
            match out[first..].iter_mut().find(|v| fits(v)) {
                Some(v) => {
                    v.words.extend(seen.words);
                    for i in seen.insts {
                        v.insts.entry(i.addr).or_insert(i);
                    }
                }
                None => out.push(Variant {
                    page,
                    words: seen.words,
                    insts: seen.insts.into_iter().map(|i| (i.addr, i)).collect(),
                    image: seen.image,
                }),
            }
        }
    }
    out
}

/// The `static` listing `variants`: each one's page and the words it was
/// compiled from.
pub fn list(s: &mut String, variants: &[&Variant]) {
    let _ = writeln!(s, "pub static VARIANTS: [Variant; {}] = [", variants.len());
    for v in variants {
        let words: Vec<String> = v
            .words
            .iter()
            .map(|(i, w)| format!("({i}, {w:#x})"))
            .collect();
        let _ = writeln!(
            s,
            "    Variant {{ page: {:#x}, words: &[{}] }},",
            v.page,
            words.join(", ")
        );
    }
    s.push_str("];\n");
}

/// The arms of a `match pc >> 12` that run `variants`, each in a module
/// `v{its number}`.
pub fn pages(s: &mut String, variants: &[&Variant]) {
    let mut by_page: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, v) in variants.iter().enumerate() {
        by_page.entry(v.page).or_default().push(i);
    }
    for (page, ids) in by_page {
        let _ = write!(s, "        {:#x} => ", page >> 12);
        pick(s, "v", &ids, "        ");
    }
}

/// A `match` running whichever of the variants `ids` is in memory, each in
/// a module `{prefix}{id}`.
pub fn pick(s: &mut String, prefix: &str, ids: &[usize], indent: &str) {
    let list: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    let _ = writeln!(s, "match cx.variant(pc, &[{}]) {{", list.join(", "));
    for i in ids {
        let _ = writeln!(s, "{indent}    Some({i}) => {prefix}{i}::run(cx, r, pc),");
    }
    let _ = writeln!(s, "{indent}    _ => pc,\n{indent}}}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_that_agree_share_a_variant() {
        // Four copies of a page: the second shows more of the first's code,
        // the third holds other code there, and the last agrees with both
        // where its own code is, but its page doesn't hold theirs.
        let images = [[1, 2, 3, 0], [1, 2, 3, 9], [1, 5, 3, 0], [7, 0, 3, 4]];
        let seen = |image: usize, at: &[u16]| Seen {
            image,
            words: at.iter().map(|&i| (i, images[image][i as usize])).collect(),
            insts: Vec::new(),
        };
        let copies = vec![
            seen(0, &[0, 1]),
            seen(1, &[1, 2]),
            seen(2, &[0, 1]),
            seen(3, &[2]),
        ];
        let word = |k: usize, _: u32, i: u16| images[k].get(i as usize).copied();
        let found = variants(BTreeMap::from([(0x8000_1000, copies)]), word);
        let words: Vec<Vec<(u16, u32)>> = found
            .iter()
            .map(|v| v.words.iter().map(|(&i, &w)| (i, w)).collect())
            .collect();
        let expected = [
            vec![(0, 1), (1, 2), (2, 3)],
            vec![(0, 1), (1, 5)],
            vec![(2, 3)],
        ];
        assert_eq!(words, expected);
        let all: Vec<&Variant> = found.iter().collect();
        let mut s = String::new();
        list(&mut s, &all[..1]);
        pages(&mut s, &all[..2]);
        let expected = "\
pub static VARIANTS: [Variant; 1] = [
    Variant { page: 0x80001000, words: &[(0, 0x1), (1, 0x2), (2, 0x3)] },
];
        0x80001 => match cx.variant(pc, &[0, 1]) {
            Some(0) => v0::run(cx, r, pc),
            Some(1) => v1::run(cx, r, pc),
            _ => pc,
        }
";
        assert_eq!(s, expected);
    }
}
