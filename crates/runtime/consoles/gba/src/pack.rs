//! What a module embeds: the console's BIOS and the game's ROM, in one
//! image.

use crate::machine::BIOS_SIZE;

const MAGIC: &[u8; 16] = b"hoist-gba-boot\n\0";

/// Where the ROM is in a pack, after the magic and the BIOS.
pub const ROM_AT: usize = MAGIC.len() + BIOS_SIZE;

/// The BIOS and the ROM as one image.
pub fn write(bios: &[u8], rom: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ROM_AT + rom.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(bios);
    out.resize(ROM_AT, 0);
    out.extend_from_slice(rom);
    out
}

/// The BIOS and the ROM in a pack; `None` if it isn't one.
pub fn read(image: &[u8]) -> Option<(&[u8], &[u8])> {
    if !image.starts_with(MAGIC) || image.len() < ROM_AT {
        return None;
    }
    Some((&image[MAGIC.len()..ROM_AT], &image[ROM_AT..]))
}

/// Whether the pack has a BIOS: one can be made without, to look at the ROM.
pub fn has_bios(bios: &[u8]) -> bool {
    bios.iter().any(|&b| b != 0)
}

/// Whether `rom` is a Game Boy Advance game: the start of the logo the BIOS
/// checks, and a byte that is always the same.
pub fn is_rom(rom: &[u8]) -> bool {
    rom.get(4..8) == Some(&[0x24, 0xFF, 0xAE, 0x51]) && rom.get(0xB2) == Some(&0x96)
}

/// A name in a ROM's header: `len` characters at `at`.
pub fn text(rom: &[u8], at: usize, len: usize) -> String {
    let b = rom.get(at..at + len).unwrap_or(&[]);
    let b = b.split(|&c| c == 0).next().unwrap_or(&[]);
    b.iter()
        .filter(|c| (0x20..0x7F).contains(*c))
        .map(|&c| c as char)
        .collect::<String>()
        .trim()
        .to_string()
}

/// The game's title in its header.
pub fn title(rom: &[u8]) -> String {
    text(rom, 0xA0, 12)
}

/// The header's own checksum, and what it should be.
pub fn checksum(rom: &[u8]) -> Option<(u8, u8)> {
    let h = rom.get(0xA0..0xBE)?;
    let sum = h[..0x1D].iter().fold(0u8, |c, b| c.wrapping_sub(*b));
    Some((h[0x1D], sum.wrapping_sub(0x19)))
}
