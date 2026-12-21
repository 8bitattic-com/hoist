//! A ROM image the user supplies. The toolchain never ships ROM data.

/// The 16-byte header NES dump files start with (iNES or NES 2.0). It is
/// written by whoever made the dump, not part of the cartridge, so the same
/// game comes with different ones.
const NES_HEADER: usize = 16;

/// The header some copiers put in front of a Super NES dump. Dumps are whole
/// kibibytes, so one with a header is 512 bytes over.
const COPIER_HEADER: usize = 512;

/// The game's own bytes: the file without a NES dump header or a Super NES
/// copier header.
fn game_data(bytes: &[u8]) -> &[u8] {
    match bytes {
        [b'N', b'E', b'S', 0x1A, ..] if bytes.len() >= NES_HEADER => &bytes[NES_HEADER..],
        _ if bytes.len() % 1024 == COPIER_HEADER => &bytes[COPIER_HEADER..],
        _ => bytes,
    }
}

/// Bytes as lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub struct Rom {
    bytes: Vec<u8>,
    sha1: String,
    /// Where the game's own bytes are in `bytes`.
    data: std::ops::Range<usize>,
}

impl Rom {
    pub fn new(bytes: Vec<u8>) -> Self {
        let start = bytes.len() - game_data(&bytes).len();
        let data = start..bytes.len();
        Self::with_data(bytes, data)
    }

    /// An image a console made, such as a disc with its BIOS, whose game is `data`.
    pub fn with_data(bytes: Vec<u8>, data: std::ops::Range<usize>) -> Self {
        let sha1 = hex(&hoist_util::sha1::digest(&bytes[data.clone()]));
        Rom { bytes, sha1, data }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The SHA-1 that identifies the game, lowercase hex: of the game's own
    /// bytes, so a dump matches whatever header it carries (as No-Intro's
    /// hashes do).
    pub fn sha1(&self) -> &str {
        &self.sha1
    }

    /// What identifies the whole image, lowercase hex: the game's SHA-1, and
    /// one of what is around it (a dump's header, a console's BIOS).
    pub fn identity(&self) -> String {
        let mut rest = self.bytes[..self.data.start].to_vec();
        rest.extend_from_slice(&self.bytes[self.data.end..]);
        format!("{}{}", self.sha1, hex(&hoist_util::sha1::digest(&rest)))
    }

    /// Size of the game's own bytes (without a dump's header).
    pub fn data_len(&self) -> usize {
        self.data.len()
    }

    /// Whether this is the ROM a library entry names by `sha1` and `size`.
    pub fn is(&self, sha1: &str, size: Option<usize>) -> bool {
        self.sha1.eq_ignore_ascii_case(sha1.trim()) && size.is_none_or(|n| n == self.data_len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nes_header_is_not_the_game() {
        let ines = Rom::new([b"NES\x1a\x01\x01\x01\x00".as_slice(), &[0; 8], b"game"].concat());
        let nes2 = Rom::new([b"NES\x1a\x01\x01\x01\x08".as_slice(), &[0; 8], b"game"].concat());
        assert_eq!(ines.sha1(), nes2.sha1());
        assert_eq!(ines.sha1(), Rom::new(b"game".to_vec()).sha1());
        assert_eq!(ines.data_len(), 4);
        assert!(nes2.is(&ines.sha1().to_uppercase(), Some(4)));
        assert!(!nes2.is(ines.sha1(), Some(20)));
    }

    #[test]
    fn copier_header_is_not_the_game() {
        let game = vec![7u8; 2048];
        let copied = Rom::new([vec![0u8; 512], game.clone()].concat());
        assert_eq!(copied.sha1(), Rom::new(game).sha1());
        assert_eq!(copied.data_len(), 2048);
    }
}
