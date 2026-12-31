//! LibCrypt, the copy protection of European games from late 1998 on: a key
//! kept in which of the disc's sectors have a subchannel Q that fails its
//! checksum. A dump's image has no subchannel, so those sectors come from an
//! `.sbi` file beside its cue sheet.

use hoist_ps1::disc::{LEAD_IN, from_bcd, lba_of_msf};
use std::path::{Path, PathBuf};

/// The `.sbi` file of the disc with this cue sheet, there or not.
pub fn sbi_path(cue: &Path) -> PathBuf {
    let path = cue.with_extension("sbi");
    let upper = cue.with_extension("SBI");
    if !path.exists() && upper.exists() {
        return upper;
    }
    path
}

/// The sectors whose Q fails its checksum, in order, from the `.sbi` of the
/// disc with this cue sheet: none without one. The disc has `sectors`.
pub fn read_sbi(cue: &Path, sectors: u32) -> Result<Vec<u32>, String> {
    let path = sbi_path(cue);
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let bytes = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        r => r.map_err(|e| err(&e))?,
    };
    let bad = parse_sbi(&bytes).ok_or_else(|| err(&"not an SBI file, or a damaged one"))?;
    if bad.last().is_some_and(|&s| s >= sectors) {
        return Err(err(&"names sectors past the end of the disc"));
    }
    Ok(bad)
}

/// The sectors an SBI file lists. Each comes with the Q it has, which isn't
/// needed: what matters is that the drive ignores it.
fn parse_sbi(bytes: &[u8]) -> Option<Vec<u32>> {
    let mut rest = bytes.strip_prefix(b"SBI\0")?;
    let mut sectors = Vec::new();
    while let [m, s, f, kind, data @ ..] = rest {
        let digits = |x: &u8| x >> 4 < 10 && x & 15 < 10;
        if ![m, s, f].into_iter().all(digits) || *s >= 0x60 || *f >= 0x75 {
            return None;
        }
        let at = lba_of_msf(from_bcd(*m), from_bcd(*s), from_bcd(*f));
        sectors.push(at.checked_sub(LEAD_IN)?);
        let len = match kind {
            1 => 10,
            2 | 3 => 3,
            _ => return None,
        };
        rest = data.get(len..)?;
    }
    sectors.sort_unstable();
    sectors.dedup();
    (rest.is_empty() && !sectors.is_empty()).then_some(sectors)
}

/// The serial number of a disc whose boot program is at `path`, such as
/// `SLES-02529` for `SLES_025.29`.
fn serial(path: &str) -> Option<String> {
    let name = path.rsplit(['\\', '/']).next()?;
    let (letters, digits) = name.split_at_checked(4)?;
    let digits: String = digits.chars().filter(char::is_ascii_digit).collect();
    (digits.len() == 5).then(|| format!("{}-{digits}", letters.to_ascii_uppercase()))
}

/// The serial number of the disc whose boot program is at `path`, when it is
/// one with LibCrypt.
pub fn protected(path: &str) -> Option<String> {
    let serial = serial(path)?;
    let (letters, digits) = serial.split_once('-')?;
    let number: u32 = digits.parse().ok()?;
    let (_, numbers) = PROTECTED.iter().find(|(l, _)| *l == letters)?;
    numbers.binary_search(&number).is_ok().then_some(serial)
}

/// The discs with LibCrypt, by serial number, as redump.org lists them. Two
/// are left out: SLES-02402 (Mánager de Liga) and SLES-03189 (102 Dalmatians)
/// were sold without it too, under the same numbers, and those discs have no
/// `.sbi` to ask for. The English Final Fantasy VIII has both SCES and SLES
/// numbers there.
#[rustfmt::skip]
const PROTECTED: &[(&str, &[u32])] = &[
    ("SCED", &[
        1979,
    ]),
    ("SCES", &[
        311, 1431, 1444, 1492, 1493, 1494, 1495, 1516, 1517, 1518, 1519, 1564,
        1695, 1700, 1701, 1702, 1703, 1704, 1763, 1882, 1909, 1979, 2004, 2005,
        2006, 2007, 2028, 2029, 2030, 2031, 2080, 2104, 2105, 2181, 2182, 2184,
        2185, 2222, 2264, 2269, 2290, 2365, 2366, 2367, 2368, 2369, 2430, 2431,
        2432, 2433, 2487, 2488, 2489, 2490, 2491, 2544, 2545, 2546, 2834, 2835,
        12080, 22080, 32080,
    ]),
    ("SLED", &[
        1340,
    ]),
    ("SLES", &[
        17, 995, 1041, 1226, 1241, 1301, 1362, 1545, 1715, 1733, 1906, 1907,
        1943, 2024, 2025, 2026, 2027, 2061, 2071, 2080, 2081, 2082, 2083, 2084,
        2086, 2112, 2113, 2118, 2207, 2208, 2209, 2210, 2211, 2292, 2293, 2328,
        2329, 2330, 2354, 2355, 2395, 2396, 2529, 2530, 2531, 2532, 2533, 2538,
        2558, 2559, 2560, 2561, 2562, 2563, 2572, 2573, 2681, 2688, 2689, 2698,
        2700, 2704, 2705, 2706, 2707, 2708, 2722, 2723, 2724, 2733, 2754, 2755,
        2756, 2763, 2766, 2767, 2768, 2769, 2824, 2830, 2831, 2839, 2857, 2858,
        2859, 2860, 2861, 2862, 2965, 2966, 2967, 2968, 2969, 2975, 2976, 2977,
        2978, 2979, 3061, 3062, 3190, 3191, 3241, 3242, 3243, 3244, 3245, 3324,
        3489, 3519, 3520, 3521, 3522, 3523, 3530, 3603, 3604, 3605, 3606, 3607,
        3626, 3648, 12080, 12081, 12082, 12083, 12084, 12328, 12329, 12330, 12558, 12559,
        12560, 12561, 12562, 12965, 12966, 12967, 12968, 12969, 22080, 22081, 22082, 22083,
        22084, 22328, 22329, 22330, 22965, 22966, 22967, 22968, 22969, 32080, 32081, 32082,
        32083, 32084, 32965, 32966, 32967, 32968, 32969,
    ]),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_sbi_file_lists_sectors() {
        let entry = |at: [u8; 3], kind: u8, len: usize| {
            let mut e = at.to_vec();
            e.push(kind);
            e.resize(4 + len, 0xEE);
            e
        };
        let file = |entries: &[Vec<u8>]| [b"SBI\0".to_vec(), entries.concat()].concat();
        let (a, b, c) = (
            entry([0x03, 0x08, 0x05], 1, 10),
            entry([0x03, 0x08, 0x10], 2, 3),
            entry([0x00, 0x02, 0x00], 3, 3),
        );
        assert_eq!(
            parse_sbi(&file(&[b, a.clone(), c, a.clone()])),
            Some(vec![0, 13_955, 13_960])
        );
        let whole = file(std::slice::from_ref(&a));
        assert_eq!(parse_sbi(&whole[..whole.len() - 1]), None);
        assert_eq!(parse_sbi(&[&whole[..], &[3]].concat()), None);
        assert_eq!(parse_sbi(b"SBI\0"), None);
        assert_eq!(parse_sbi(&a), None);
        assert_eq!(parse_sbi(&file(&[entry([3, 8, 5], 4, 10)])), None);
        assert_eq!(parse_sbi(&file(&[entry([3, 0x0A, 5], 1, 10)])), None);
        assert_eq!(parse_sbi(&file(&[entry([3, 8, 0x75], 1, 10)])), None);
        // In the lead-in.
        assert_eq!(parse_sbi(&file(&[entry([0, 1, 0x74], 1, 10)])), None);
    }

    #[test]
    fn protected_discs_are_known_by_their_serial() {
        // MediEvil, and the third disc of Final Fantasy VIII, by both numbers.
        assert_eq!(protected("SCES_003.11").as_deref(), Some("SCES-00311"));
        let third = protected("GAME\\sles_220.80");
        assert_eq!(third.as_deref(), Some("SLES-22080"));
        assert_eq!(protected("SCES_220.80").as_deref(), Some("SCES-22080"));
        // Metal Gear Solid.
        assert_eq!(protected("SLES_013.70"), None);
        assert_eq!(protected("SLUS_003.11"), None);
        assert_eq!(protected("PSX.EXE"), None);
        assert_eq!(protected(""), None);
        for (_, numbers) in PROTECTED {
            assert!(numbers.is_sorted_by(|a, b| a < b));
        }
    }
}
