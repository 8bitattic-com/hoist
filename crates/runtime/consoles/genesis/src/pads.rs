//! Controllers, and the I/O chip's three ports they plug into.

/// A six-button controller's buttons, in the order the console gives them.
pub const BUTTONS: [&str; 12] = [
    "up", "down", "left", "right", "b", "c", "a", "start", "z", "y", "x", "mode",
];

/// How many controllers there can be, by number: four for each of the
/// console's ports, of which one in the port itself is the first, then the
/// J-Cart's.
pub const PADS: usize = 10;
/// The controllers in the console's own ports.
pub const PORT_PADS: [usize; 2] = [0, 4];
/// The J-Cart's, in ports 2 and 3.
pub const J_CART: [usize; 2] = [8, 9];

/// What an empty port's lines read.
pub const EMPTY: u8 = 0x3F;

/// Master clocks without a change on its line after which a controller
/// starts over: about 1.5 ms.
const TIMEOUT: u64 = 80_000;

/// A six-button controller.
#[derive(Clone, Copy)]
pub struct Pad {
    /// The buttons held, a bit each as in [`BUTTONS`].
    pub buttons: u16,
    /// The level of the line that selects what it answers.
    th: bool,
    /// How often that has risen since it started over: past the third, it
    /// answers as a three-button one until then.
    rises: u8,
    changed: u64,
}

impl Pad {
    pub(crate) fn new() -> Pad {
        Pad {
            buttons: 0,
            th: true,
            rises: 0,
            changed: 0,
        }
    }

    /// Set its select line at time `t`.
    pub fn select(&mut self, th: bool, t: u64) {
        if th == self.th {
            return;
        }
        if t.saturating_sub(self.changed) > TIMEOUT {
            self.rises = 0;
        }
        self.changed = t;
        self.th = th;
        if th {
            self.rises = (self.rises + 1).min(4);
        }
    }

    /// Its six lines at time `t`, low where a button is held.
    pub fn read(&self, t: u64) -> u8 {
        let rises = if t.saturating_sub(self.changed) > TIMEOUT {
            0
        } else {
            self.rises
        };
        let held = self.buttons as u8;
        let extra = (self.buttons >> 8) as u8 & 0xF;
        let v = match (self.th, rises) {
            // The four it has more than a three-button one.
            (true, 3) => held & 0x30 | extra,
            (true, _) => held & 0x3F,
            // All four directions at once tell the six-button one.
            (false, 2) => held >> 2 & 0x30 | 0xF,
            (false, 3) => held >> 2 & 0x30,
            (false, _) => held >> 2 & 0x30 | held & 3 | 0xC,
        };
        !v & 0x3F
    }

    /// Its lines on a port that is always read with the select line at `th`,
    /// as a three-button controller's.
    pub fn read_plain(&self, th: bool) -> u8 {
        Pad {
            th,
            rises: 0,
            ..*self
        }
        .read(self.changed)
    }
}

/// One of the I/O chip's ports.
#[derive(Clone, Copy)]
pub struct Port {
    pub data: u8,
    /// The lines the console drives.
    pub control: u8,
    pub serial: u8,
}

impl Port {
    pub(crate) fn new() -> Port {
        Port {
            data: 0x7F,
            control: 0,
            serial: 0,
        }
    }

    /// The select line's level: high unless driven low.
    pub fn th(&self) -> bool {
        self.data & 0x40 != 0 || self.control & 0x40 == 0
    }

    /// What the port reads, with `lines` driven by the controller.
    pub fn read(&self, lines: u8) -> u8 {
        let driven = self.control | 0x80;
        self.data & driven | (lines | 0x40) & !driven
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_buttons_answer_in_turn() {
        let mut pad = Pad::new();
        // Up, b, start, x.
        pad.buttons = 1 | 1 << 4 | 1 << 7 | 1 << 10;
        let mut seen = Vec::new();
        for i in 0..8u64 {
            pad.select(i % 2 == 0, i * 100);
            seen.push(!pad.read(i * 100) & 0x3F);
        }
        assert_eq!(seen, [0x11, 0x2D, 0x11, 0x2D, 0x11, 0x2F, 0x14, 0x20]);
        // Then as a three-button one, however often it is asked.
        for i in 8..30u64 {
            pad.select(i % 2 == 0, i * 100);
            let seen = !pad.read(i * 100) & 0x3F;
            assert_eq!(seen, [0x11, 0x2D][i as usize % 2]);
        }
        // Left alone, it starts over.
        let later = 3000 + 2 * TIMEOUT;
        assert_eq!(!pad.read(later) & 0x3F, 0x2D);
        for i in 0..4u64 {
            pad.select(i % 2 == 0, later + i * 100);
        }
        assert_eq!(!pad.read(later + 300) & 0x3F, 0x2F);
    }

    #[test]
    fn an_empty_port_reads_high() {
        assert_eq!(Port::new().read(EMPTY), 0x7F);
    }
}
