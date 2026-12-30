//! The Controller Pak: 32 KiB of battery-backed SRAM in a controller, which
//! games keep in one file system, by the SDK. The controller passes on reads
//! and writes of 32 bytes, with checks of its own.
//!
//! As the n64brew wiki has it: Joybus Protocol, Controller Pak, and
//! Controller Pak/Filesystem.

/// Its SRAM.
pub const SIZE: usize = 0x8000;
/// What the controller reads or writes at once.
const BLOCK: usize = 32;
/// The file system's pages.
const PAGE: usize = 256;

/// A Controller Pak.
#[derive(Debug, Clone)]
pub struct Pak {
    pub data: Vec<u8>,
    /// The data changed since the host last looked.
    pub dirty: bool,
}

impl Pak {
    /// A new pak, formatted. Each has its own serial number, by which games
    /// tell when one is changed for another.
    pub fn new(serial: u8) -> Pak {
        let mut data = vec![0; SIZE];
        // Page 0: the pak's identity, and its three copies.
        let mut id = [0u8; BLOCK];
        id[..24].copy_from_slice(b"hoist Controller Pak    ");
        id[23] = serial;
        // A Controller Pak, of one bank.
        id[0x19] = 1;
        id[0x1A] = 1;
        let sum = id[..28].as_chunks::<2>().0.iter();
        let sum = sum.fold(0u16, |s, w| s.wrapping_add(u16::from_be_bytes(*w)));
        id[28..30].copy_from_slice(&sum.to_be_bytes());
        id[30..].copy_from_slice(&0xFFF2u16.wrapping_sub(sum).to_be_bytes());
        for at in [0x20, 0x60, 0x80, 0xC0] {
            data[at..at + BLOCK].copy_from_slice(&id);
        }
        // Pages 1 and 2: which pages are free, all but these first five,
        // and a copy. Then pages 3 and 4, the notes: none.
        let mut free = [0u8; PAGE];
        for entry in free[5 * 2..].as_chunks_mut::<2>().0 {
            entry[1] = 3;
        }
        free[1] = free[2..].iter().fold(0, |s, b| s.wrapping_add(*b));
        for page in [1, 2] {
            data[page * PAGE..][..PAGE].copy_from_slice(&free);
        }
        Pak { data, dirty: false }
    }

    /// The controller's answer to a read (02h) from `address`: 32 bytes and
    /// their check.
    pub fn read(&self, address: u16) -> Vec<u8> {
        let mut out = match self.block(address) {
            Some(at) => self.data[at..at + BLOCK].to_vec(),
            // The upper half: nothing is there.
            None => vec![0; BLOCK],
        };
        out.push(data_check(&out));
        out
    }

    /// The controller's answer to a write (03h) to `address`: the check of
    /// what it got.
    pub fn write(&mut self, address: u16, bytes: &[u8; BLOCK]) -> Vec<u8> {
        if let Some(at) = self.block(address) {
            let block = &mut self.data[at..at + BLOCK];
            self.dirty |= block != bytes;
            block.copy_from_slice(bytes);
        }
        vec![data_check(bytes)]
    }

    fn block(&self, address: u16) -> Option<usize> {
        let at = address as usize;
        (at < SIZE).then_some(at / BLOCK * BLOCK)
    }
}

/// The answers of a controller that has no pak, or won't use it: the check is
/// inverted.
pub fn no_read() -> Vec<u8> {
    let mut out = vec![0; BLOCK];
    out.push(!data_check(&out));
    out
}

pub fn no_write(bytes: &[u8; BLOCK]) -> Vec<u8> {
    vec![!data_check(bytes)]
}

/// The address in a command, whose low 5 bits check the others; `None` if
/// they don't match.
pub fn address(bytes: [u8; 2]) -> Option<u16> {
    /// What each bit adds, from the top.
    const CHECK: [u8; 11] = [
        0x01, 0x1A, 0x0D, 0x1C, 0x0E, 0x07, 0x19, 0x16, 0x0B, 0x1F, 0x15,
    ];
    let v = u16::from_be_bytes(bytes);
    let set = (0..11).filter(|i| v & 0x8000 >> i != 0);
    let check = set.fold(0, |c, i| c ^ CHECK[i]);
    (check == (v & 0x1F) as u8).then_some(v & !0x1F)
}

/// The check of data: a CRC of polynomial 85h.
fn data_check(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |crc, b| {
        (0..8).fold(crc ^ b, |c, _| {
            c << 1 ^ if c & 0x80 != 0 { 0x85 } else { 0 }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_pak_is_formatted() {
        let pak = Pak::new(2);
        let word = |at: usize| u16::from_be_bytes([pak.data[at], pak.data[at + 1]]);
        for id in [0x20, 0x60, 0x80, 0xC0] {
            let sum = (0..14).fold(0u16, |s, i| s.wrapping_add(word(id + i * 2)));
            assert_eq!(word(id + 28), sum);
            assert_eq!(sum.wrapping_add(word(id + 30)), 0xFFF2);
            assert_eq!(pak.data[id + 0x18..id + 0x1C], [0, 1, 1, 0]);
        }
        for page in [0x100, 0x200] {
            // 123 pages free, of 3 each: 171h.
            assert_eq!(word(page), 0x71);
            assert!((1..5).all(|i| word(page + i * 2) == 0));
            assert!((5..128).all(|i| word(page + i * 2) == 3));
        }
        assert!(pak.data[0x300..].iter().all(|&b| b == 0));
        assert_ne!(pak.data, Pak::new(3).data);
    }

    #[test]
    fn checks() {
        // Addresses games send: the ID block, and the bank's register.
        assert_eq!(address([0x00, 0x35]), Some(0x20));
        assert_eq!(address([0x80, 0x01]), Some(0x8000));
        assert_eq!(address([0x00, 0x20]), None);
        // A CRC over a message and its own CRC is 0.
        let mut m = b"123456789".to_vec();
        m.push(data_check(&m));
        assert_eq!(data_check(&m), 0);
        // The Rumble Pak's writes, stop and start.
        assert_eq!(data_check(&[0; 32]), 0);
        assert_eq!(data_check(&[1; 32]), 0xEB);
        assert_eq!(data_check(&[0x80; 32]), 0xB8);
    }
}
