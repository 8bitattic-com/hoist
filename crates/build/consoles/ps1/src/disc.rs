//! Reading a disc image for a build: a cue sheet and its bin files (or
//! several, for a game on several discs), the ISO 9660 file system on the
//! data track, and what it says about the game (its boot program, its
//! licence region).

use crate::libcrypt;
use hoist_ps1::cpu::Exe;
use hoist_ps1::disc::{DiscInfo, Gap, LEAD_IN, MediaFile, SECTOR, Track};
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// Whether `path` has the extension `ext`, in any case.
fn has_extension(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// The cue sheets of the game in `files`: themselves, or the ones an `.m3u`
/// playlist lists, in order. `None` when they are neither.
pub fn cue_sheets(files: &[PathBuf]) -> Option<Result<Vec<PathBuf>, String>> {
    if let [path] = files
        && has_extension(path, "m3u")
    {
        return Some(read_m3u(path));
    }
    let cues = !files.is_empty() && files.iter().all(|f| has_extension(f, "cue"));
    cues.then(|| Ok(files.to_vec()))
}

/// The cue sheets an `.m3u` playlist lists, relative to it.
fn read_m3u(path: &Path) -> Result<Vec<PathBuf>, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = std::fs::read_to_string(path).map_err(|e| err(&e))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let cues: Vec<PathBuf> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| dir.join(l))
        .collect();
    if cues.is_empty() {
        return Err(err(&"lists no discs"));
    }
    if let Some(c) = cues.iter().find(|c| !has_extension(c, "cue")) {
        return Err(err(&format!("{}: not a cue sheet", c.display())));
    }
    Ok(cues)
}

/// The file a cue sheet's `FILE` line names, which may be without quotes if
/// it has no spaces.
fn file_name(line: &str) -> Option<&str> {
    match line.split('"').nth(1) {
        Some(name) => Some(name),
        None => line.split_whitespace().nth(1),
    }
}

/// Sectors in a cue sheet's `mm:ss:ff`, if a disc can be that long.
fn sectors_of(msf: &str) -> Option<u32> {
    let f: Vec<u32> = msf
        .split(':')
        .map(|x| x.parse().ok())
        .collect::<Option<_>>()?;
    match f[..] {
        [m @ 0..=99, s @ 0..=59, fr @ 0..=74] => Some((m * 60 + s) * 75 + fr),
        _ => None,
    }
}

/// A disc's table of contents and the files making up its image, from a cue
/// sheet, and what an `.sbi` file beside it adds.
pub fn read_cue(path: &Path) -> Result<(DiscInfo, Vec<u8>), String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = std::fs::read_to_string(path).map_err(|e| err(&e))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let no_start = |n: u8| format!("track {n} has no INDEX 01");
    let mut files: Vec<MediaFile> = Vec::new();
    let mut tracks: Vec<Track> = Vec::new();
    let mut data: Vec<u8> = Vec::new();
    // The image's sector where the current file starts, and the current track.
    let mut file_start = 0u32;
    let mut current: Option<(u8, bool)> = None;
    let mut pregap: Option<u32> = None;
    // Gaps not in the files: so far, and the ones still to place (the
    // current track's `PREGAP`, before its index 1, and the last track's
    // `POSTGAP`, before the next index).
    let mut gaps: Vec<Gap> = Vec::new();
    let mut pending_pregap: Option<u32> = None;
    let mut pending_postgap: Option<u32> = None;
    // The disc's sector for the image's `image`, after the gaps so far.
    let on_disc = |gaps: &[Gap], image: u32| image + gaps.iter().map(|g| g.len).sum::<u32>();
    // A gap before the image's sector `image`.
    let add_gap = |gaps: &mut Vec<Gap>, image: u32, len: u32| {
        let at = on_disc(gaps, image);
        gaps.push(Gap { at, len });
    };
    for line in text.lines() {
        let line = line.trim();
        let word = line.split_whitespace().next().unwrap_or("");
        match word {
            "FILE" => {
                let name = file_name(line).ok_or_else(|| err(&format!("bad FILE line: {line}")))?;
                let bytes =
                    std::fs::read(dir.join(name)).map_err(|e| err(&format!("{name}: {e}")))?;
                if bytes.len() % SECTOR != 0 {
                    return Err(err(&format!("{name} is not whole 2352-byte sectors")));
                }
                file_start = (data.len() / SECTOR) as u32;
                files.push(MediaFile {
                    name: name.to_string(),
                    size: bytes.len() as u64,
                });
                data.extend_from_slice(&bytes);
            }
            "TRACK" => {
                let mut parts = line.split_whitespace().skip(1);
                let n: u8 = parts
                    .next()
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(|| err(&format!("bad TRACK line: {line}")))?;
                let kind = parts.next().unwrap_or("");
                if kind != "AUDIO" && kind != "MODE2/2352" && kind != "MODE1/2352" {
                    return Err(err(&format!(
                        "track {n} is {kind}: only raw 2352-byte sectors are supported"
                    )));
                }
                if let Some((n, _)) = current {
                    return Err(err(&no_start(n)));
                }
                current = Some((n, kind == "AUDIO"));
                pregap = None;
            }
            "INDEX" => {
                let mut parts = line.split_whitespace().skip(1);
                let index: u32 = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                let at = parts
                    .next()
                    .and_then(sectors_of)
                    .ok_or_else(|| err(&format!("bad INDEX line: {line}")))?;
                let image = file_start + at;
                if image >= (data.len() / SECTOR) as u32 {
                    return Err(err(&format!("past the end of its file: {line}")));
                }
                if let Some(len) = pending_postgap.take() {
                    add_gap(&mut gaps, image, len);
                }
                if index == 1
                    && let Some(len) = pending_pregap.take()
                {
                    // The track's pregap is the gap, unless it has an index 0.
                    pregap = pregap.or(Some(on_disc(&gaps, image)));
                    add_gap(&mut gaps, image, len);
                }
                let lba = on_disc(&gaps, image);
                if index == 0 {
                    pregap = Some(lba);
                } else if index == 1
                    && let Some((number, audio)) = current.take()
                {
                    tracks.push(Track {
                        number,
                        audio,
                        pregap: pregap.unwrap_or(lba),
                        start: lba,
                    });
                }
            }
            "PREGAP" | "POSTGAP" => {
                let len = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(sectors_of)
                    .ok_or_else(|| err(&format!("bad {word} line: {line}")))?;
                if word == "POSTGAP" {
                    pending_postgap = Some(len);
                } else if !tracks.is_empty() {
                    pending_pregap = Some(len);
                } else if len != LEAD_IN {
                    // The first track's is the lead-in before LBA 0.
                    return Err(err(&"the first track's PREGAP must be 00:02:00"));
                }
            }
            _ => {}
        }
    }
    if let Some((n, _)) = current {
        return Err(err(&no_start(n)));
    }
    if tracks.is_empty() || tracks[0].audio {
        return Err(err(&"no data track"));
    }
    let image = (data.len() / SECTOR) as u32;
    if let Some(len) = pending_postgap {
        add_gap(&mut gaps, image, len);
    }
    let mut info = DiscInfo {
        tracks,
        sectors: on_disc(&gaps, image),
        gaps,
        bad_q: Vec::new(),
        files,
        licence: String::new(),
    };
    info.bad_q = libcrypt::read_sbi(path, info.sectors)?;
    info.licence = licence(&data)?;
    Ok((info, data))
}

/// The region the disc of the cue sheet at `path` is licensed for, without
/// reading all of the disc.
pub fn region(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let file = text.lines().map(str::trim).find(|l| l.starts_with("FILE"));
    let name = file
        .and_then(file_name)
        .ok_or_else(|| format!("{}: names no file", path.display()))?;
    let image = path.with_file_name(name);
    let err = |e: std::io::Error| format!("{}: {e}", image.display());
    let mut start = Vec::new();
    let file = std::fs::File::open(&image).map_err(err)?;
    file.take(5 * SECTOR as u64)
        .read_to_end(&mut start)
        .map_err(err)?;
    licence(&start).map_err(|e| format!("{}: {e}", image.display()))
}

/// The region a disc is licensed for, from the licence sector of its image.
fn licence(data: &[u8]) -> Result<String, String> {
    let s = data
        .get(4 * SECTOR + 24..5 * SECTOR)
        .ok_or("disc too short")?;
    let text = String::from_utf8_lossy(s);
    if text.contains("Amer") {
        Ok("SCEA".into())
    } else if text.contains("Euro") {
        Ok("SCEE".into())
    } else {
        Ok("SCEI".into())
    }
}

/// The user data of a Mode 2 Form 1 sector.
fn user(data: &[u8], lba: u32) -> Option<&[u8]> {
    let sector = data.as_chunks::<SECTOR>().0.get(lba as usize)?;
    sector.get(24..24 + 2048)
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default())
}

/// The user data of the sectors `size` bytes from sector `extent` cover.
fn extent(data: &[u8], extent: u32, size: u32) -> impl Iterator<Item = Option<&[u8]>> {
    (0..size.div_ceil(2048)).map(move |s| user(data, extent.checked_add(s)?))
}

/// The files a directory's sector lists: each one's name, first sector and
/// size. A damaged record ends the list.
fn records(sector: &[u8]) -> impl Iterator<Item = (&[u8], u32, u32)> {
    let mut rest = sector;
    std::iter::from_fn(move || {
        let (record, after) = rest.split_at_checked(*rest.first()? as usize)?;
        rest = after;
        let name = record.get(33..33 + *record.get(32)? as usize)?;
        Some((name, le32(record, 2), le32(record, 10)))
    })
}

/// A file's bytes, by its path on the disc (`\DIR\NAME.EXT;1`).
pub fn read_file(data: &[u8], path: &str) -> Option<Vec<u8>> {
    let pvd = user(data, 16)?;
    if &pvd[1..6] != b"CD001" {
        return None;
    }
    let mut at = (le32(pvd, 156 + 2), le32(pvd, 156 + 10));
    let parts = path.split('\\').filter(|p| !p.is_empty());
    let plain = |name: &str| name.split(';').next().unwrap_or("").to_ascii_uppercase();
    let mut found = false;
    for part in parts {
        let want = plain(part);
        at = extent(data, at.0, at.1)
            .map_while(|sector| sector)
            .flat_map(records)
            .find(|(name, ..)| plain(&String::from_utf8_lossy(name)) == want)
            .map(|(_, first, size)| (first, size))?;
        found = true;
    }
    if !found {
        return None;
    }
    let mut out = Vec::new();
    for sector in extent(data, at.0, at.1) {
        out.extend_from_slice(sector?);
    }
    out.truncate(at.1 as usize);
    Some(out)
}

/// The boot program's path, from `SYSTEM.CNF` (or `PSX.EXE` without one).
pub fn boot_path(data: &[u8]) -> Option<String> {
    let Some(cnf) = read_file(data, "SYSTEM.CNF") else {
        return Some("PSX.EXE".into());
    };
    let text = String::from_utf8_lossy(&cnf);
    let line = text.lines().find(|l| l.trim_start().starts_with("BOOT"))?;
    let value = line.split_once('=')?.1.trim();
    let path = match value.split_at_checked(6) {
        Some((device, path)) if device.eq_ignore_ascii_case("cdrom:") => path,
        _ => value,
    }
    .trim_start_matches(['\\', '/']);
    Some(path.split(';').next()?.to_string())
}

/// The game's boot program.
pub fn boot_exe(data: &[u8]) -> Option<(String, Exe)> {
    let path = boot_path(data)?;
    let bytes = read_file(data, &path)?;
    Some((path, Exe::parse(&bytes)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_playlist_lists_the_discs() {
        let dir = std::env::temp_dir().join(format!("hoist-m3u-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m3u = dir.join("game.m3u");
        let listed = |text: &str| {
            std::fs::write(&m3u, text).unwrap();
            cue_sheets(std::slice::from_ref(&m3u)).unwrap()
        };
        assert_eq!(
            listed("#EXTM3U\r\ngame (Disc 1).cue\r\n\r\ngame (Disc 2).cue\r\n"),
            Ok(vec![
                dir.join("game (Disc 1).cue"),
                dir.join("game (Disc 2).cue")
            ])
        );
        assert!(listed("").is_err());
        assert!(listed("game (Disc 1).bin").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
        let files = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        for cues in [files(&["game.cue"]), files(&["b.cue", "a.cue"])] {
            assert_eq!(cue_sheets(&cues), Some(Ok(cues)));
        }
        assert_eq!(cue_sheets(&files(&["game.gb"])), None);
    }

    #[test]
    fn gaps_from_the_cue_sheet() {
        let dir = std::env::temp_dir().join(format!("hoist-cue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.bin"), vec![0u8; 300 * SECTOR]).unwrap();
        std::fs::write(dir.join("audio.bin"), vec![1u8; 100 * SECTOR]).unwrap();
        let cue = dir.join("game.cue");
        std::fs::write(
            &cue,
            "FILE \"data.bin\" BINARY\n  TRACK 01 MODE2/2352\n    PREGAP 00:02:00\n    INDEX 01 00:00:00\n\
             FILE audio.bin BINARY\n  TRACK 02 AUDIO\n    PREGAP 00:02:00\n    INDEX 01 00:00:00\n    POSTGAP 00:01:00\n",
        )
        .unwrap();
        let (info, data) = read_cue(&cue).unwrap();
        assert_eq!(region(&cue), Ok(info.licence.clone()));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(data.len(), 400 * SECTOR);
        assert_eq!(info.tracks[1].pregap, 300);
        assert_eq!(info.tracks[1].start, 450);
        assert_eq!(
            info.gaps,
            vec![Gap { at: 300, len: 150 }, Gap { at: 550, len: 75 }]
        );
        assert_eq!(info.sectors, 625);
        assert_eq!(info.image_sectors(), 400);
        assert_eq!(info.image_sector(299), Some(299));
        assert_eq!(info.image_sector(300), None);
        assert_eq!(info.image_sector(450), Some(300));
        assert_eq!(info.image_sector(549), Some(399));
        assert_eq!(info.image_sector(550), None);
    }

    /// An image whose file system holds `files` in its root.
    fn image(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut data = vec![0u8; (20 + files.len()) * SECTOR];
        let at = |sector: usize| sector * SECTOR + 24;
        let pvd = at(16);
        data[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
        data[pvd + 158..pvd + 162].copy_from_slice(&18u32.to_le_bytes());
        data[pvd + 166..pvd + 170].copy_from_slice(&2048u32.to_le_bytes());
        let mut o = at(18);
        for (i, (name, bytes)) in files.iter().enumerate() {
            let len = 33 + name.len();
            data[o] = len as u8;
            data[o + 2..o + 6].copy_from_slice(&(20 + i as u32).to_le_bytes());
            data[o + 10..o + 14].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            data[o + 32] = name.len() as u8;
            data[o + 33..o + len].copy_from_slice(name.as_bytes());
            o += len;
            data[at(20 + i)..at(20 + i) + bytes.len()].copy_from_slice(bytes);
        }
        data
    }

    #[test]
    fn the_boot_program_in_any_case() {
        for (cnf, path) in [
            ("BOOT = cdrom:\\SLES_1.23;1\r\n", "SLES_1.23"),
            ("BOOT=CDROM:\\SLES_1.23;1\r\n", "SLES_1.23"),
            ("BOOT = cdrom:EXE\\A.EXE;1\r\n", "EXE\\A.EXE"),
            ("BOOT = A;1", "A"),
        ] {
            let data = image(&[("SYSTEM.CNF;1", cnf.as_bytes())]);
            assert_eq!(boot_path(&data).as_deref(), Some(path), "{cnf}");
        }
        assert_eq!(boot_path(&image(&[])).as_deref(), Some("PSX.EXE"));
    }

    #[test]
    fn a_damaged_directory_is_no_crash() {
        let good = image(&[("A;1", b"one"), ("B.TXT;1", b"two")]);
        assert_eq!(read_file(&good, "\\b.txt;1").as_deref(), Some(&b"two"[..]));
        assert_eq!(read_file(&good, "C"), None);
        assert_eq!(read_file(&good, ""), None);
        // Every byte of the volume's and the directory's sectors, damaged.
        let volume = 16 * SECTOR + 24;
        let directory = 18 * SECTOR + 24;
        for at in (volume..volume + 190).chain(directory..directory + 80) {
            for v in [0, 1, 40, 0x7F, 0xFF] {
                let mut bad = good.clone();
                bad[at] = v;
                read_file(&bad, "B.TXT");
            }
        }
        // Records filling the sector, the last one cut off by its end.
        let mut full = good.clone();
        for r in full[directory..directory + 2048].chunks_mut(36) {
            r[0] = 36;
        }
        assert_eq!(read_file(&full, "B.TXT"), None);
    }

    #[test]
    fn a_damaged_cue_sheet_is_refused() {
        let dir = std::env::temp_dir().join(format!("hoist-bad-cue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.bin"), vec![0u8; 300 * SECTOR]).unwrap();
        let cue = dir.join("game.cue");
        let read = |rest: &str| {
            let text = format!("FILE \"data.bin\" BINARY\n  TRACK 01 MODE2/2352\n{rest}");
            std::fs::write(&cue, text).unwrap();
            read_cue(&cue).map(|(info, _)| info.tracks.len())
        };
        assert_eq!(read("INDEX 01 00:00:00\n"), Ok(1));
        for (rest, why) in [
            ("INDEX 01 99999999:00:00\n", "bad INDEX"),
            ("INDEX 01 00:00\n", "bad INDEX"),
            ("INDEX 01 00:04:00\n", "past the end"),
            ("", "track 1 has no INDEX 01"),
            (
                "INDEX 00 00:00:00\nTRACK 02 AUDIO\nINDEX 01 00:01:00\n",
                "track 1 has no",
            ),
            ("INDEX 01 00:00:00\nTRACK 02 AUDIO\n", "track 2 has no"),
        ] {
            let e = read(rest).unwrap_err();
            assert!(e.contains(why), "{rest}: {e}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
