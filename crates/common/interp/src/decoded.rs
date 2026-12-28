//! Decoded instructions of code in RAM.

/// The longest an instruction can be, on the consoles that use this.
const LONGEST: usize = 4;
/// How many are kept: enough for 8 KiB of code in a row.
const SLOTS: usize = 0x2000;

/// Instructions decoded from memory that can change, for CPUs with 16-bit
/// program counters. Each is used again while memory holds the bytes it was
/// decoded from, which are compared every time: nothing need tell this about
/// writes, DMA or bank switches.
pub struct Decoded<T> {
    slots: Vec<Option<Box<Slot<T>>>>,
}

struct Slot<T> {
    key: u32,
    bytes: [u8; LONGEST],
    inst: T,
}

impl<T> Default for Decoded<T> {
    fn default() -> Self {
        // Most games run little code from RAM, or none.
        Decoded { slots: Vec::new() }
    }
}

impl<T> Decoded<T> {
    /// The instruction at `pc` as memory is now, which `peek` reads without
    /// side effects. `key` is `pc`, with whatever else decides how its bytes
    /// decode above its 24 bits. `lift` decodes it from the bytes it is given.
    #[inline]
    pub fn get(
        &mut self,
        key: u32,
        pc: u32,
        peek: impl Fn(u32) -> u8,
        lift: impl FnOnce(&mut dyn FnMut(u32) -> u8) -> T,
    ) -> &T {
        // The program counter wraps within its bank.
        let bytes: [u8; LONGEST] =
            std::array::from_fn(|k| peek(pc & !0xFFFF | pc.wrapping_add(k as u32) & 0xFFFF));
        if self.slots.is_empty() {
            self.slots.resize_with(SLOTS, || None);
        }
        let slot = &mut self.slots[key as usize % SLOTS];
        let held = slot
            .as_ref()
            .is_some_and(|s| s.key == key && s.bytes == bytes);
        if !held {
            let inst = lift(&mut |a| bytes[(a.wrapping_sub(pc) & 0xFFFF) as usize]);
            *slot = Some(Box::new(Slot { key, bytes, inst }));
        }
        &slot.as_ref().expect("just filled").inst
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_again_only_what_changed() {
        let mut ram = vec![0u8; 0x1_0000];
        let mut code = Decoded::default();
        let mut lifts = 0;
        // What it reads is the instruction: its first three bytes.
        let mut get = |ram: &[u8], key: u32, pc: u32| {
            let inst = code.get(
                key,
                pc,
                |a| ram[a as usize],
                |fetch| {
                    lifts += 1;
                    [0, 1, 2].map(|k| fetch((pc + k) & 0xFFFF))
                },
            );
            (*inst, lifts)
        };
        assert_eq!(get(&ram, 0xC000, 0xC000), ([0, 0, 0], 1));
        assert_eq!(get(&ram, 0xC000, 0xC000), ([0, 0, 0], 1));
        ram[0xC002] = 7;
        assert_eq!(get(&ram, 0xC000, 0xC000), ([0, 0, 7], 2));
        ram[0xBFFF] = 7;
        assert_eq!(get(&ram, 0xC000, 0xC000), ([0, 0, 7], 2));
        // Another way to decode the same bytes, and another address.
        assert_eq!(get(&ram, 1 << 24 | 0xC000, 0xC000), ([0, 0, 7], 3));
        assert_eq!(get(&ram, 0xE000, 0xE000), ([0, 0, 0], 4));
        assert_eq!(get(&ram, 0xC000, 0xC000), ([0, 0, 7], 5));
        // It wraps at the end of memory.
        ram[0] = 9;
        assert_eq!(get(&ram, 0xFFFE, 0xFFFE), ([0, 0, 9], 6));
    }
}
