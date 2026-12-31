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

/// How many each of the console's ports has numbers for.
pub const PLACES: usize = 4;

/// What goes into the console's ports, by its number for the host. The J-Cart's
/// take only the first.
pub const PAD: u32 = 0;
pub const THREE_BUTTON_PAD: u32 = 1;
pub const TEAM_PLAYER: u32 = 2;
/// EA's, which has a plug for each port: the first has its controllers' lines,
/// the second picks the controller.
pub const FOUR_WAY_PLAY: u32 = 3;
/// The names of those, and how many controllers each has in either port.
pub const DEVICES: [(&str, [usize; 2]); 4] = [
    ("pad", [1, 1]),
    ("three-button-pad", [1, 1]),
    ("team-player", [PLACES, PLACES]),
    ("four-way-play", [PLACES, 0]),
];
/// How many of [`BUTTONS`] a three-button pad has.
pub const THREE_BUTTONS: usize = 8;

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

    /// Unplugged and plugged in again, it starts over.
    pub fn restart(&mut self) {
        self.rises = 0;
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

    /// Its lines with the select line at `th`, as a three-button controller's.
    pub fn read_plain(&self, th: bool) -> u8 {
        Pad {
            th,
            rises: 0,
            ..*self
        }
        .read(self.changed)
    }
}

/// The lines of EA's 4-Way Play on the first port, with the second's at
/// `picked`: those of the controller it picks, which `pad` gives, or what tells
/// a game that it is there (Plutiedev, "EA multitap").
pub fn four_way_play(picked: u8, pad: impl FnOnce(usize) -> u8) -> u8 {
    if picked & 0x40 != 0 {
        0x3C
    } else {
        pad(picked as usize >> 4 & 3)
    }
}

/// Sega's Team Player, set to MULTI: four controllers on one port.
///
/// The console lowers TH to start, then changes TR for each four bits, which
/// the Team Player answers on TL when it has them ready: two zeros, what is in
/// each of its places, and what is held there (Plutiedev, "Sega multitap").
#[derive(Clone, Copy)]
pub struct TeamPlayer {
    th: bool,
    tr: bool,
    /// How many of `packet` it has gone through, with TH low.
    step: usize,
    /// What it sends, four bits each: kept as TH falls. Past its end, ones.
    packet: [u8; 18],
}

impl TeamPlayer {
    pub(crate) fn new() -> TeamPlayer {
        TeamPlayer {
            th: true,
            tr: true,
            step: 0,
            packet: [0xF; 18],
        }
    }

    /// Set its lines. `held` has the buttons of the controllers plugged in.
    pub fn select(&mut self, th: bool, tr: bool, held: [Option<u16>; 4]) {
        if th {
            self.step = 0;
        } else if self.th {
            self.packet = packet(held);
        } else if tr != self.tr {
            self.step += 1;
        }
        (self.th, self.tr) = (th, tr);
    }

    /// Its six lines.
    pub fn read(&self) -> u8 {
        let bits = match (self.th, self.step) {
            (true, _) => 0x3,
            (false, 0) => 0xF,
            (false, n) => self.packet.get(n - 1).copied().unwrap_or(0xF),
        };
        0x20 | (self.tr as u8) << 4 | bits
    }
}

/// What a Team Player sends for these controllers, all six-button ones.
fn packet(held: [Option<u16>; 4]) -> [u8; 18] {
    const SIX_BUTTONS: u8 = 1;
    const NOTHING: u8 = 0xF;
    let mut packet = [0xF; 18];
    packet[..2].fill(0);
    let mut at = 6;
    for (n, held) in held.into_iter().enumerate() {
        packet[2 + n] = if held.is_some() { SIX_BUTTONS } else { NOTHING };
        // In the order of [`BUTTONS`], low where one is held.
        for part in held.into_iter().flat_map(|h| [h, h >> 4, h >> 8]) {
            packet[at] = !(part as u8) & 0xF;
            at += 1;
        }
    }
    packet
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

    /// The level of the lines the console drives; the others are high.
    pub fn out(&self) -> u8 {
        self.data | !self.control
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

    #[test]
    fn a_team_player_sends_what_is_in_it() {
        // Right and Start; nothing; Up, X and Mode; nothing held.
        let held = [Some(1 << 3 | 1 << 7), None, Some(1 | 0xC00), Some(0)];
        let mut team = TeamPlayer::new();
        assert_eq!(team.read(), 0x33);
        team.select(false, true, held);
        assert_eq!(team.read(), 0x3F);
        let mut tr = true;
        let mut seen = Vec::new();
        for _ in 0..17 {
            tr = !tr;
            team.select(false, tr, [None; 4]);
            assert_eq!(team.read() & 0x30, 0x20 | (tr as u8) << 4, "TL follows TR");
            seen.push(team.read() & 0xF);
        }
        let six = [0, 0, 1, 0xF, 1, 1, 7, 7, 0xF, 0xE, 0xF, 3, 0xF, 0xF, 0xF];
        assert_eq!(seen[..15], six);
        assert_eq!(seen[15..], [0xF; 2], "nothing more");
        // TH up in the middle starts it over.
        team.select(true, true, held);
        assert_eq!(team.read(), 0x33);
        team.select(false, true, [None; 4]);
        team.select(false, false, held);
        assert_eq!(team.read(), 0x20);
    }
}
