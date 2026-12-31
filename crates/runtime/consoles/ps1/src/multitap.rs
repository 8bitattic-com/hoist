//! The Multitap: four pads on one port, A to D, each with a memory card slot,
//! of which only A's has a card.
//!
//! A game reads one pad by its place (01h to 04h in place of a pad's 01h), or
//! all four in one long transfer, which it asks for with bit 0 of the third
//! byte of the transfer before. All four pads then get their commands at once,
//! while A's replies go out, and B's to D's follow. The bytes the game sends
//! where the replies are become the pads' commands in the next long transfer,
//! if that follows at once; otherwise each pad is only read. A long transfer
//! that isn't a read (42h) ends after four bytes, which Crash Team Racing
//! counts on (psx-spx, "Multitap Controller Access", and Mednafen's multitap,
//! with its notes from the real one).

use crate::sio::{PLACES, Pad};

/// Bytes each pad has in a long transfer.
const EACH: usize = 8;
/// A long transfer's bytes before the first pad's.
const HEAD: usize = 3;
/// A plain read.
const READ: [u8; EACH] = [0x42, 0, 0, 0, 0, 0, 0, 0];

pub struct Multitap {
    /// The game asked for the next transfer to be a long one.
    asked: bool,
    /// This long transfer is a read, the only kind that gets further than its
    /// head.
    read: bool,
    /// What each pad is sent in a long transfer.
    commands: [[u8; EACH]; PLACES],
    /// `commands` are from the transfer that has just ended.
    given: bool,
    replies: [[u8; EACH]; PLACES],
    /// The pads that take another byte.
    going: [bool; PLACES],
}

impl Default for Multitap {
    fn default() -> Self {
        Multitap {
            asked: false,
            read: false,
            commands: [READ; PLACES],
            given: false,
            replies: [[0xFF; EACH]; PLACES],
            going: [false; PLACES],
        }
    }
}

impl Multitap {
    /// A transfer begins, with a pad (`pad`) or a card. Returns whether it is
    /// a long one.
    pub fn begin(&mut self, pad: bool) -> bool {
        if !std::mem::take(&mut self.given) {
            self.commands = [READ; PLACES];
        }
        pad && self.asked
    }

    /// A pad's transfer has got to its third byte, `byte`.
    pub fn ask(&mut self, byte: u8) {
        self.asked = byte & 1 != 0;
    }

    /// One byte of a long transfer, from the second on (`step` 1): the reply,
    /// and whether there is more. `pads` are the ones plugged in.
    pub fn byte(
        &mut self,
        step: usize,
        byte: u8,
        mut pads: [Option<&mut Pad>; PLACES],
    ) -> (u8, bool) {
        if step == 1 {
            self.read = byte == 0x42;
            return (0x80, true);
        }
        if step == 2 {
            self.ask(byte);
            self.going = pads.each_ref().map(|p| p.is_some());
            return (0x5A, self.going != [false; PLACES]);
        }
        if !self.read {
            return (0xFF, false);
        }
        let (place, i) = ((step - HEAD) / EACH, (step - HEAD) % EACH);
        let mut refused = false;
        if place == 0 {
            for (n, pad) in pads.iter_mut().enumerate() {
                self.replies[n][i] = 0xFF;
                if let Some(pad) = pad.as_mut().filter(|_| self.going[n]) {
                    // It says what it is before it knows the command.
                    let id = pad.id();
                    let (reply, more) = pad.byte(i + 1, self.commands[n][i]);
                    self.replies[n][i] = if i == 0 { id } else { reply };
                    self.going[n] = more;
                    refused |= i == 0 && !more;
                }
            }
        }
        self.commands[place][i] = byte;
        // A pad that takes no such command ends the transfer.
        let last = step == HEAD + PLACES * EACH - 1;
        self.given = last;
        (self.replies[place][i], !last && !refused)
    }
}
