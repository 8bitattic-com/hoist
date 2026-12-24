//! Reading a disc image for a build: a cue sheet and its bin files (or
//! several, for a game on several discs), the ISO 9660 file system on the
//! data track, and what it says about the game (its boot program, its
//! licence region).

use hoist_ps1::cpu::Exe;
use hoist_ps1::disc::{DiscInfo, Gap, LEAD_IN, MediaFile, SECTOR, Track};
use std::path::{Path, PathBuf};

/// Whether `path` has the extension `ext`, in any case.
fn has_extension(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// The cue sheets of the game at `path`: itself, or the ones an `.m3u`
/// playlist lists, in order. `None` when it is neither.
pub fn cue_sheets(path: &Path) -> Option<Result<Vec<PathBuf>, String>> {
    if has_extension(path, "m3u") {
        return Some(read_m3u(path));
    }
    has_extension(path, "cue").then(|| Ok(vec![path.to_path_buf()]))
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

/// Sectors in a cue sheet's `mm:ss:ff`.
fn sectors_of(msf: &str) -> Option<u32> {
    let f: Vec<u32> = msf
        .split(':')
        .map(|x| x.parse().ok())
        .collect::<Option<_>>()?;
    match f[..] {
        [m, s, fr] => Some((m * 60 + s) * 75 + fr),
        _ => None,
    }
}

/// A disc's table of contents and the files making up its image, from a cue sheet.
pub fn read_cue(path: &Path) -> Result<(DiscInfo, Vec<u8>), String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = std::fs::read_to_string(path).map_err(|e| err(&e))?;
    let dir = path.parent().unwrap_or(Path::new("."));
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
                let name = line
                    .split('"')
                    .nth(1)
                    .ok_or_else(|| err(&format!("bad FILE line: {line}")))?;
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
                current = Some((n, kind == "AUDIO"));
                pregap = None;
            }
            "INDEX" => {
                let mut parts = line.split_whitespace().skip(1);
                let index: u32 = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                let msf = parts.next().unwrap_or("");
                let f: Vec<u32> = msf.split(':').filter_map(|x| x.parse().ok()).collect();
                if f.len() != 3 {
                    return Err(err(&format!("bad INDEX line: {line}")));
                }
                let image = file_start + (f[0] * 60 + f[1]) * 75 + f[2];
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
        files,
        licence: String::new(),
    };
    info.licence = licence(&data)?;
    Ok((info, data))
}

/// The region the disc is licensed for, from its licence sector.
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
    let at = lba as usize * SECTOR;
    data.get(at + 24..at + 24 + 2048)
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default())
}

/// A file's bytes, by its path on the disc (`\DIR\NAME.EXT;1`).
pub fn read_file(data: &[u8], path: &str) -> Option<Vec<u8>> {
    let pvd = user(data, 16)?;
    if &pvd[1..6] != b"CD001" {
        return None;
    }
    let mut extent = le32(pvd, 156 + 2);
    let mut size = le32(pvd, 156 + 10);
    let parts: Vec<&str> = path
        .trim_start_matches('\\')
        .split('\\')
        .filter(|p| !p.is_empty())
        .collect();
    for (i, part) in parts.iter().enumerate() {
        let want = part.to_ascii_uppercase();
        let want = want.split(';').next().unwrap_or("");
        let mut found = None;
        'dir: for s in 0..size.div_ceil(2048) {
            let sec = user(data, extent + s)?;
            let mut o = 0;
            while o < 2048 {
                let len = sec[o] as usize;
                if len == 0 {
                    break;
                }
                let name_len = sec[o + 32] as usize;
                let name =
                    String::from_utf8_lossy(&sec[o + 33..o + 33 + name_len]).to_ascii_uppercase();
                if name.split(';').next() == Some(want) {
                    found = Some((le32(sec, o + 2), le32(sec, o + 10)));
                    break 'dir;
                }
                o += len;
            }
        }
        let (e, n) = found?;
        extent = e;
        size = n;
        if i + 1 == parts.len() {
            let mut out = Vec::with_capacity(size as usize);
            for s in 0..size.div_ceil(2048) {
                out.extend_from_slice(user(data, extent + s)?);
            }
            out.truncate(size as usize);
            return Some(out);
        }
    }
    None
}

/// The boot program's path, from `SYSTEM.CNF` (or `PSX.EXE` without one).
pub fn boot_path(data: &[u8]) -> Option<String> {
    let Some(cnf) = read_file(data, "SYSTEM.CNF") else {
        return Some("PSX.EXE".into());
    };
    let text = String::from_utf8_lossy(&cnf);
    let line = text.lines().find(|l| l.trim_start().starts_with("BOOT"))?;
    let value = line.split_once('=')?.1.trim();
    let path = value
        .strip_prefix("cdrom:")
        .unwrap_or(value)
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
            cue_sheets(&m3u).unwrap()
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
        let cue = Path::new("game.cue");
        assert_eq!(cue_sheets(cue), Some(Ok(vec![cue.to_path_buf()])));
        assert_eq!(cue_sheets(Path::new("game.gb")), None);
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
             FILE \"audio.bin\" BINARY\n  TRACK 02 AUDIO\n    PREGAP 00:02:00\n    INDEX 01 00:00:00\n    POSTGAP 00:01:00\n",
        )
        .unwrap();
        let (info, data) = read_cue(&cue).unwrap();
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
}
