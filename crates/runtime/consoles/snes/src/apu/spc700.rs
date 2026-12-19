//! The SPC700, the sound unit's 8-bit CPU: a plain interpreter.
//!
//! The sound program is uploaded by the game at run time, so it is hardware
//! as far as a build is concerned and is never recompiled. [`Spc700::step`]
//! runs one instruction against a [`Bus`] and returns the cycles it took.

/// The memory the SPC700 sees: RAM, with the sound unit's registers at
/// `$F0-$FF`.
pub trait Bus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, v: u8);
}

/// Carry.
pub const C: u8 = 0x01;
/// Zero.
pub const Z: u8 = 0x02;
/// Interrupt enable (the sound unit has no interrupt sources).
pub const I: u8 = 0x04;
/// Half carry.
pub const H: u8 = 0x08;
/// Break.
pub const B: u8 = 0x10;
/// Direct page: `$0100-$01FF` when set, `$0000-$00FF` otherwise.
pub const P: u8 = 0x20;
/// Overflow.
pub const V: u8 = 0x40;
/// Negative.
pub const N: u8 = 0x80;

/// Cycles per opcode. Taken branches add two.
#[rustfmt::skip]
const CYCLES: [u8; 256] = [
    // 0  1  2  3  4  5  6  7  8  9  A  B  C  D   E  F
    2, 8, 4, 5, 3, 4, 3, 6, 2, 6, 5, 4, 5, 4,  6, 8, // 0
    2, 8, 4, 5, 4, 5, 5, 6, 5, 5, 6, 5, 2, 2,  4, 6, // 1
    2, 8, 4, 5, 3, 4, 3, 6, 2, 6, 5, 4, 5, 4,  5, 4, // 2
    2, 8, 4, 5, 4, 5, 5, 6, 5, 5, 6, 5, 2, 2,  3, 8, // 3
    2, 8, 4, 5, 3, 4, 3, 6, 2, 6, 4, 4, 5, 4,  6, 6, // 4
    2, 8, 4, 5, 4, 5, 5, 6, 5, 5, 4, 5, 2, 2,  4, 3, // 5
    2, 8, 4, 5, 3, 4, 3, 6, 2, 6, 4, 4, 5, 4,  5, 5, // 6
    2, 8, 4, 5, 4, 5, 5, 6, 5, 5, 5, 5, 2, 2,  3, 6, // 7
    2, 8, 4, 5, 3, 4, 3, 6, 2, 6, 5, 4, 5, 2,  4, 5, // 8
    2, 8, 4, 5, 4, 5, 5, 6, 5, 5, 5, 5, 2, 2, 12, 5, // 9
    3, 8, 4, 5, 3, 4, 3, 6, 2, 6, 4, 4, 5, 2,  4, 4, // A
    2, 8, 4, 5, 4, 5, 5, 6, 5, 5, 5, 5, 2, 2,  3, 4, // B
    3, 8, 4, 5, 4, 5, 4, 7, 2, 5, 6, 4, 5, 2,  4, 9, // C
    2, 8, 4, 5, 5, 6, 6, 7, 4, 5, 5, 5, 2, 2,  6, 3, // D
    2, 8, 4, 5, 3, 4, 3, 6, 2, 4, 5, 3, 4, 3,  4, 3, // E
    2, 8, 4, 5, 4, 5, 5, 6, 3, 4, 5, 4, 2, 2,  4, 3, // F
];

/// Cycles a taken branch adds.
const TAKEN: u32 = 2;
/// Cycles that pass per [`Spc700::step`] once `SLEEP` or `STOP` halted the CPU.
const HALTED: u32 = 2;

/// The SPC700's registers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spc700 {
    pub a: u8,
    pub x: u8,
    pub y: u8,
    /// Stack pointer; the stack is page 1.
    pub sp: u8,
    pub pc: u16,
    /// Flags, `NVPBHIZC`.
    pub psw: u8,
    /// `SLEEP` or `STOP` ran: with no interrupts to wake it, the CPU stays halted.
    pub halted: bool,
}

/// How an ALU or load/store instruction finds its memory operand.
#[derive(Clone, Copy)]
enum Mode {
    Dp,
    DpX,
    DpY,
    Abs,
    AbsX,
    AbsY,
    /// `(X)`
    IndX,
    /// `(dp+X)`
    IdxInd,
    /// `(dp)+Y`
    IndIdx,
}

impl Spc700 {
    /// The registers as the boot ROM's first instruction finds them.
    pub fn new() -> Self {
        Spc700 {
            a: 0,
            x: 0,
            y: 0,
            sp: 0xEF,
            pc: 0xFFC0,
            psw: Z,
            halted: false,
        }
    }

    fn flag(&self, f: u8) -> bool {
        self.psw & f != 0
    }

    fn set(&mut self, f: u8, on: bool) {
        if on {
            self.psw |= f;
        } else {
            self.psw &= !f;
        }
    }

    /// Set N and Z from a byte.
    pub fn set_nz(&mut self, v: u8) {
        self.set(Z, v == 0);
        self.set(N, v & 0x80 != 0);
    }

    fn set_nz16(&mut self, v: u16) {
        self.set(Z, v == 0);
        self.set(N, v & 0x8000 != 0);
    }

    fn fetch(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch(bus) as u16;
        let hi = self.fetch(bus) as u16;
        lo | hi << 8
    }

    /// The address of direct-page offset `off`.
    fn dp(&self, off: u8) -> u16 {
        (if self.flag(P) { 0x100 } else { 0 }) | off as u16
    }

    fn read_dp(&mut self, bus: &mut impl Bus, off: u8) -> u8 {
        bus.read(self.dp(off))
    }

    fn write_dp(&mut self, bus: &mut impl Bus, off: u8, v: u8) {
        bus.write(self.dp(off), v);
    }

    /// A word in the direct page; the high byte wraps within the page.
    fn read_dp16(&mut self, bus: &mut impl Bus, off: u8) -> u16 {
        let lo = self.read_dp(bus, off) as u16;
        let hi = self.read_dp(bus, off.wrapping_add(1)) as u16;
        lo | hi << 8
    }

    fn read16(&mut self, bus: &mut impl Bus, addr: u16) -> u16 {
        let lo = bus.read(addr) as u16;
        let hi = bus.read(addr.wrapping_add(1)) as u16;
        lo | hi << 8
    }

    fn push(&mut self, bus: &mut impl Bus, v: u8) {
        bus.write(0x100 | self.sp as u16, v);
        self.sp = self.sp.wrapping_sub(1);
    }

    fn pop(&mut self, bus: &mut impl Bus) -> u8 {
        self.sp = self.sp.wrapping_add(1);
        bus.read(0x100 | self.sp as u16)
    }

    fn push16(&mut self, bus: &mut impl Bus, v: u16) {
        self.push(bus, (v >> 8) as u8);
        self.push(bus, v as u8);
    }

    fn pop16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.pop(bus) as u16;
        let hi = self.pop(bus) as u16;
        lo | hi << 8
    }

    /// Fetch a memory operand's bytes and work out its address.
    fn address(&mut self, bus: &mut impl Bus, mode: Mode) -> u16 {
        match mode {
            Mode::Dp => {
                let d = self.fetch(bus);
                self.dp(d)
            }
            Mode::DpX => {
                let d = self.fetch(bus);
                self.dp(d.wrapping_add(self.x))
            }
            Mode::DpY => {
                let d = self.fetch(bus);
                self.dp(d.wrapping_add(self.y))
            }
            Mode::Abs => self.fetch16(bus),
            Mode::AbsX => self.fetch16(bus).wrapping_add(self.x as u16),
            Mode::AbsY => self.fetch16(bus).wrapping_add(self.y as u16),
            Mode::IndX => self.dp(self.x),
            Mode::IdxInd => {
                let d = self.fetch(bus).wrapping_add(self.x);
                self.read_dp16(bus, d)
            }
            Mode::IndIdx => {
                let d = self.fetch(bus);
                self.read_dp16(bus, d).wrapping_add(self.y as u16)
            }
        }
    }

    fn adc(&mut self, a: u8, b: u8) -> u8 {
        let r = a as u32 + b as u32 + self.flag(C) as u32;
        self.set(C, r > 0xFF);
        let r = r as u8;
        self.set(H, (a ^ b ^ r) & 0x10 != 0);
        self.set(V, !(a ^ b) & (a ^ r) & 0x80 != 0);
        self.set_nz(r);
        r
    }

    fn cmp(&mut self, a: u8, b: u8) {
        self.set(C, a >= b);
        self.set_nz(a.wrapping_sub(b));
    }

    /// The six two-operand operations, by the top three bits of their
    /// opcodes: OR, AND, EOR, CMP, ADC, SBC. CMP returns `a` unchanged.
    fn alu(&mut self, kind: u8, a: u8, b: u8) -> u8 {
        let r = match kind {
            0 => a | b,
            1 => a & b,
            2 => a ^ b,
            3 => {
                self.cmp(a, b);
                return a;
            }
            4 => return self.adc(a, b),
            _ => return self.adc(a, !b),
        };
        self.set_nz(r);
        r
    }

    /// ASL, ROL, LSR, ROR by `kind` 0-3.
    fn shift(&mut self, kind: u8, v: u8) -> u8 {
        let carry = self.flag(C) as u8;
        let r = match kind {
            0 | 1 => {
                self.set(C, v & 0x80 != 0);
                v << 1 | if kind == 1 { carry } else { 0 }
            }
            _ => {
                self.set(C, v & 1 != 0);
                v >> 1 | if kind == 3 { carry << 7 } else { 0 }
            }
        };
        self.set_nz(r);
        r
    }

    /// Read-modify-write on memory: `f` maps the old value to the new one.
    fn modify(&mut self, bus: &mut impl Bus, mode: Mode, f: impl FnOnce(&mut Self, u8) -> u8) {
        let addr = self.address(bus, mode);
        let v = bus.read(addr);
        let r = f(self, v);
        bus.write(addr, r);
    }

    fn inc(&mut self, v: u8) -> u8 {
        let r = v.wrapping_add(1);
        self.set_nz(r);
        r
    }

    fn dec(&mut self, v: u8) -> u8 {
        let r = v.wrapping_sub(1);
        self.set_nz(r);
        r
    }

    /// Read a relative offset and take the branch when `taken`; returns the
    /// extra cycles.
    fn branch(&mut self, bus: &mut impl Bus, taken: bool) -> u32 {
        let rel = self.fetch(bus) as i8;
        if taken {
            self.pc = self.pc.wrapping_add(rel as u16);
            TAKEN
        } else {
            0
        }
    }

    /// The operand of the single-bit instructions: a 13-bit address and a
    /// bit number. Returns the address and the bit's mask.
    fn bit_operand(&mut self, bus: &mut impl Bus) -> (u16, u8) {
        let w = self.fetch16(bus);
        (w & 0x1FFF, 1 << (w >> 13))
    }

    /// Store with the dummy read the SPC700 makes of the destination first
    /// (which matters for the timer outputs, cleared by reading).
    fn store(&mut self, bus: &mut impl Bus, mode: Mode, v: u8) {
        let addr = self.address(bus, mode);
        bus.read(addr);
        bus.write(addr, v);
    }

    fn load(&mut self, bus: &mut impl Bus, mode: Mode) -> u8 {
        let addr = self.address(bus, mode);
        let v = bus.read(addr);
        self.set_nz(v);
        v
    }

    fn ya(&self) -> u16 {
        (self.y as u16) << 8 | self.a as u16
    }

    fn set_ya(&mut self, v: u16) {
        self.a = v as u8;
        self.y = (v >> 8) as u8;
    }

    /// The instructions whose low opcode nibble is 4-9 and high nibble is
    /// below `$C`: OR, AND, EOR, CMP, ADC and SBC in all their forms.
    fn alu_group(&mut self, bus: &mut impl Bus, op: u8) {
        let kind = op >> 5;
        let odd = op & 0x10 != 0;
        let mode = match (op & 0x0F, odd) {
            (4, false) => Mode::Dp,
            (4, true) => Mode::DpX,
            (5, false) => Mode::Abs,
            (5, true) => Mode::AbsX,
            (6, false) => Mode::IndX,
            (6, true) => Mode::AbsY,
            (7, false) => Mode::IdxInd,
            (7, true) => Mode::IndIdx,
            (8, false) => {
                // A, #imm
                let b = self.fetch(bus);
                self.a = self.alu(kind, self.a, b);
                return;
            }
            (8, true) => {
                // dp, #imm
                let b = self.fetch(bus);
                let d = self.fetch(bus);
                let a = self.read_dp(bus, d);
                let r = self.alu(kind, a, b);
                if kind != 3 {
                    self.write_dp(bus, d, r);
                }
                return;
            }
            (_, false) => {
                // dp, dp: source first
                let s = self.fetch(bus);
                let b = self.read_dp(bus, s);
                let d = self.fetch(bus);
                let a = self.read_dp(bus, d);
                let r = self.alu(kind, a, b);
                if kind != 3 {
                    self.write_dp(bus, d, r);
                }
                return;
            }
            (_, true) => {
                // (X), (Y)
                let b = self.read_dp(bus, self.y);
                let a = self.read_dp(bus, self.x);
                let r = self.alu(kind, a, b);
                if kind != 3 {
                    self.write_dp(bus, self.x, r);
                }
                return;
            }
        };
        let addr = self.address(bus, mode);
        let b = bus.read(addr);
        self.a = self.alu(kind, self.a, b);
    }

    /// Run one instruction; returns the cycles it took.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        if self.halted {
            return HALTED;
        }
        let op = self.fetch(bus);
        let mut cycles = CYCLES[op as usize] as u32;
        let bit = 1u8 << (op >> 5);
        match op & 0x0F {
            1 => {
                // TCALL n
                self.push16(bus, self.pc);
                self.pc = self.read16(bus, 0xFFDE - 2 * (op >> 4) as u16);
                return cycles;
            }
            2 => {
                // SET1 / CLR1 dp.bit
                let d = self.fetch(bus);
                let v = self.read_dp(bus, d);
                let v = if op & 0x10 == 0 { v | bit } else { v & !bit };
                self.write_dp(bus, d, v);
                return cycles;
            }
            3 => {
                // BBS / BBC dp.bit, rel
                let d = self.fetch(bus);
                let v = self.read_dp(bus, d);
                let want = op & 0x10 == 0;
                return cycles + self.branch(bus, (v & bit != 0) == want);
            }
            4..=9 if op < 0xC0 => {
                self.alu_group(bus, op);
                return cycles;
            }
            _ => {}
        }
        match op {
            0x00 => {}
            0x20 => self.set(P, false),
            0x40 => self.set(P, true),
            0x60 => self.set(C, false),
            0x80 => self.set(C, true),
            0xA0 => self.set(I, true),
            0xC0 => self.set(I, false),
            0xE0 => self.psw &= !(V | H),
            0xED => self.psw ^= C,

            // ---- branches ----
            0x10 => cycles += self.branch(bus, !self.flag(N)),
            0x30 => cycles += self.branch(bus, self.flag(N)),
            0x50 => cycles += self.branch(bus, !self.flag(V)),
            0x70 => cycles += self.branch(bus, self.flag(V)),
            0x90 => cycles += self.branch(bus, !self.flag(C)),
            0xB0 => cycles += self.branch(bus, self.flag(C)),
            0xD0 => cycles += self.branch(bus, !self.flag(Z)),
            0xF0 => cycles += self.branch(bus, self.flag(Z)),
            0x2F => {
                // BRA: its cycle count already includes the jump.
                self.branch(bus, true);
            }
            0x2E | 0xDE => {
                // CBNE dp / dp+X, rel
                let mode = if op == 0x2E { Mode::Dp } else { Mode::DpX };
                let addr = self.address(bus, mode);
                let v = bus.read(addr);
                cycles += self.branch(bus, self.a != v);
            }
            0x6E => {
                // DBNZ dp, rel
                let d = self.fetch(bus);
                let v = self.read_dp(bus, d).wrapping_sub(1);
                self.write_dp(bus, d, v);
                cycles += self.branch(bus, v != 0);
            }
            0xFE => {
                self.y = self.y.wrapping_sub(1);
                cycles += self.branch(bus, self.y != 0);
            }

            // ---- jumps and calls ----
            0x5F => self.pc = self.fetch16(bus),
            0x1F => {
                let addr = self.fetch16(bus).wrapping_add(self.x as u16);
                self.pc = self.read16(bus, addr);
            }
            0x3F => {
                let target = self.fetch16(bus);
                self.push16(bus, self.pc);
                self.pc = target;
            }
            0x4F => {
                let lo = self.fetch(bus);
                self.push16(bus, self.pc);
                self.pc = 0xFF00 | lo as u16;
            }
            0x6F => self.pc = self.pop16(bus),
            0x7F => {
                self.psw = self.pop(bus);
                self.pc = self.pop16(bus);
            }
            0x0F => {
                // BRK
                self.push16(bus, self.pc);
                self.push(bus, self.psw);
                self.set(B, true);
                self.set(I, false);
                self.pc = self.read16(bus, 0xFFDE);
            }
            0xEF | 0xFF => self.halted = true,

            // ---- stack ----
            0x0D => self.push(bus, self.psw),
            0x2D => self.push(bus, self.a),
            0x4D => self.push(bus, self.x),
            0x6D => self.push(bus, self.y),
            0x8E => self.psw = self.pop(bus),
            0xAE => self.a = self.pop(bus),
            0xCE => self.x = self.pop(bus),
            0xEE => self.y = self.pop(bus),

            // ---- shifts, INC and DEC ----
            0x1C | 0x3C | 0x5C | 0x7C => self.a = self.shift(op >> 5, self.a),
            0x0B | 0x2B | 0x4B | 0x6B => self.modify(bus, Mode::Dp, |c, v| c.shift(op >> 5, v)),
            0x1B | 0x3B | 0x5B | 0x7B => self.modify(bus, Mode::DpX, |c, v| c.shift(op >> 5, v)),
            0x0C | 0x2C | 0x4C | 0x6C => self.modify(bus, Mode::Abs, |c, v| c.shift(op >> 5, v)),
            0xBC => self.a = self.inc(self.a),
            0x3D => self.x = self.inc(self.x),
            0xFC => self.y = self.inc(self.y),
            0x9C => self.a = self.dec(self.a),
            0x1D => self.x = self.dec(self.x),
            0xDC => self.y = self.dec(self.y),
            0xAB => self.modify(bus, Mode::Dp, Self::inc),
            0xBB => self.modify(bus, Mode::DpX, Self::inc),
            0xAC => self.modify(bus, Mode::Abs, Self::inc),
            0x8B => self.modify(bus, Mode::Dp, Self::dec),
            0x9B => self.modify(bus, Mode::DpX, Self::dec),
            0x8C => self.modify(bus, Mode::Abs, Self::dec),

            // ---- loads ----
            0xE8 => {
                self.a = self.fetch(bus);
                self.set_nz(self.a);
            }
            0xE4 => self.a = self.load(bus, Mode::Dp),
            0xF4 => self.a = self.load(bus, Mode::DpX),
            0xE5 => self.a = self.load(bus, Mode::Abs),
            0xF5 => self.a = self.load(bus, Mode::AbsX),
            0xF6 => self.a = self.load(bus, Mode::AbsY),
            0xE6 => self.a = self.load(bus, Mode::IndX),
            0xE7 => self.a = self.load(bus, Mode::IdxInd),
            0xF7 => self.a = self.load(bus, Mode::IndIdx),
            0xBF => {
                // MOV A, (X)+
                self.a = self.load(bus, Mode::IndX);
                self.x = self.x.wrapping_add(1);
            }
            0xCD => {
                self.x = self.fetch(bus);
                self.set_nz(self.x);
            }
            0xF8 => self.x = self.load(bus, Mode::Dp),
            0xF9 => self.x = self.load(bus, Mode::DpY),
            0xE9 => self.x = self.load(bus, Mode::Abs),
            0x8D => {
                self.y = self.fetch(bus);
                self.set_nz(self.y);
            }
            0xEB => self.y = self.load(bus, Mode::Dp),
            0xFB => self.y = self.load(bus, Mode::DpX),
            0xEC => self.y = self.load(bus, Mode::Abs),

            // ---- stores ----
            0xC4 => self.store(bus, Mode::Dp, self.a),
            0xD4 => self.store(bus, Mode::DpX, self.a),
            0xC5 => self.store(bus, Mode::Abs, self.a),
            0xD5 => self.store(bus, Mode::AbsX, self.a),
            0xD6 => self.store(bus, Mode::AbsY, self.a),
            0xC6 => self.store(bus, Mode::IndX, self.a),
            0xC7 => self.store(bus, Mode::IdxInd, self.a),
            0xD7 => self.store(bus, Mode::IndIdx, self.a),
            0xAF => {
                // MOV (X)+, A
                bus.write(self.dp(self.x), self.a);
                self.x = self.x.wrapping_add(1);
            }
            0xD8 => self.store(bus, Mode::Dp, self.x),
            0xD9 => self.store(bus, Mode::DpY, self.x),
            0xC9 => self.store(bus, Mode::Abs, self.x),
            0xCB => self.store(bus, Mode::Dp, self.y),
            0xDB => self.store(bus, Mode::DpX, self.y),
            0xCC => self.store(bus, Mode::Abs, self.y),
            0x8F => {
                // MOV dp, #imm
                let v = self.fetch(bus);
                self.store(bus, Mode::Dp, v);
            }
            0xFA => {
                // MOV dp, dp: source first; the destination is not read.
                let s = self.fetch(bus);
                let v = self.read_dp(bus, s);
                let d = self.fetch(bus);
                self.write_dp(bus, d, v);
            }

            // ---- register moves ----
            0x7D => {
                self.a = self.x;
                self.set_nz(self.a);
            }
            0xDD => {
                self.a = self.y;
                self.set_nz(self.a);
            }
            0x5D => {
                self.x = self.a;
                self.set_nz(self.x);
            }
            0xFD => {
                self.y = self.a;
                self.set_nz(self.y);
            }
            0x9D => {
                self.x = self.sp;
                self.set_nz(self.x);
            }
            0xBD => self.sp = self.x,

            // ---- compares with X and Y ----
            0xC8 => {
                let v = self.fetch(bus);
                self.cmp(self.x, v);
            }
            0x3E | 0x1E => {
                let mode = if op == 0x3E { Mode::Dp } else { Mode::Abs };
                let addr = self.address(bus, mode);
                let v = bus.read(addr);
                self.cmp(self.x, v);
            }
            0xAD => {
                let v = self.fetch(bus);
                self.cmp(self.y, v);
            }
            0x7E | 0x5E => {
                let mode = if op == 0x7E { Mode::Dp } else { Mode::Abs };
                let addr = self.address(bus, mode);
                let v = bus.read(addr);
                self.cmp(self.y, v);
            }

            // ---- 16-bit operations on YA ----
            0xBA => {
                let d = self.fetch(bus);
                let v = self.read_dp16(bus, d);
                self.set_ya(v);
                self.set_nz16(v);
            }
            0xDA => {
                // MOVW dp, YA reads the low byte first.
                let d = self.fetch(bus);
                self.read_dp(bus, d);
                self.write_dp(bus, d, self.a);
                self.write_dp(bus, d.wrapping_add(1), self.y);
            }
            0x3A | 0x1A => {
                // INCW / DECW dp
                let d = self.fetch(bus);
                let v = self.read_dp16(bus, d);
                let v = if op == 0x3A {
                    v.wrapping_add(1)
                } else {
                    v.wrapping_sub(1)
                };
                self.write_dp(bus, d, v as u8);
                self.write_dp(bus, d.wrapping_add(1), (v >> 8) as u8);
                self.set_nz16(v);
            }
            0x7A | 0x9A => {
                // ADDW / SUBW YA, dp: two byte additions, flags from the high one.
                let d = self.fetch(bus);
                let v = self.read_dp16(bus, d);
                let v = if op == 0x7A { v } else { !v };
                self.set(C, op == 0x9A);
                let lo = self.adc(self.a, v as u8);
                let hi = self.adc(self.y, (v >> 8) as u8);
                self.a = lo;
                self.y = hi;
                self.set(Z, lo == 0 && hi == 0);
            }
            0x5A => {
                // CMPW YA, dp
                let d = self.fetch(bus);
                let v = self.read_dp16(bus, d);
                let ya = self.ya();
                self.set(C, ya >= v);
                self.set_nz16(ya.wrapping_sub(v));
            }
            0xCF => {
                // MUL YA: flags from Y only.
                let r = self.y as u16 * self.a as u16;
                self.set_ya(r);
                self.set_nz(self.y);
            }
            0x9E => self.div(),
            0xDF => {
                // DAA A
                if self.flag(C) || self.a > 0x99 {
                    self.a = self.a.wrapping_add(0x60);
                    self.set(C, true);
                }
                if self.flag(H) || self.a & 0x0F > 0x09 {
                    self.a = self.a.wrapping_add(0x06);
                }
                self.set_nz(self.a);
            }
            0xBE => {
                // DAS A
                if !self.flag(C) || self.a > 0x99 {
                    self.a = self.a.wrapping_sub(0x60);
                    self.set(C, false);
                }
                if !self.flag(H) || self.a & 0x0F > 0x09 {
                    self.a = self.a.wrapping_sub(0x06);
                }
                self.set_nz(self.a);
            }
            0x9F => {
                // XCN A
                self.a = self.a.rotate_left(4);
                self.set_nz(self.a);
            }

            // ---- single bits ----
            0x0E | 0x4E => {
                // TSET1 / TCLR1 abs
                let addr = self.fetch16(bus);
                let v = bus.read(addr);
                self.set_nz(self.a.wrapping_sub(v));
                let r = if op == 0x0E { v | self.a } else { v & !self.a };
                bus.write(addr, r);
            }
            0x0A | 0x2A | 0x4A | 0x6A | 0x8A | 0xAA => {
                // OR1, AND1, EOR1 and MOV1 into C; `/m.b` forms use the bit inverted.
                let (addr, mask) = self.bit_operand(bus);
                let b = bus.read(addr) & mask != 0;
                let c = self.flag(C);
                let c = match op {
                    0x0A => c | b,
                    0x2A => c | !b,
                    0x4A => c & b,
                    0x6A => c & !b,
                    0x8A => c ^ b,
                    _ => b,
                };
                self.set(C, c);
            }
            0xCA | 0xEA => {
                // MOV1 m.b, C / NOT1 m.b
                let (addr, mask) = self.bit_operand(bus);
                let v = bus.read(addr);
                let r = match op {
                    0xEA => v ^ mask,
                    _ if self.flag(C) => v | mask,
                    _ => v & !mask,
                };
                bus.write(addr, r);
            }
            _ => unreachable!("every opcode is decoded above"),
        }
        cycles
    }

    /// DIV YA, X, including what the chip does when the quotient does not
    /// fit in A.
    fn div(&mut self) {
        let ya = self.ya() as u32;
        let (x, y) = (self.x as u32, self.y as u32);
        self.set(H, y & 15 >= x & 15);
        self.set(V, y >= x);
        if y < x << 1 {
            self.a = (ya / x) as u8;
            self.y = (ya % x) as u8;
        } else {
            let over = ya - (x << 9);
            self.a = (255 - over / (256 - x)) as u8;
            self.y = (x + over % (256 - x)) as u8;
        }
        self.set_nz(self.a);
    }
}

impl Default for Spc700 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram(Vec<u8>);
    impl Bus for Ram {
        fn read(&mut self, a: u16) -> u8 {
            self.0[a as usize]
        }
        fn write(&mut self, a: u16, v: u8) {
            self.0[a as usize] = v;
        }
    }

    /// Run `code` from `$0200` until the PC leaves it; returns the CPU, RAM and cycles.
    fn run(code: &[u8], setup: impl FnOnce(&mut Spc700, &mut Ram)) -> (Spc700, Ram, u32) {
        let mut ram = Ram(vec![0; 0x10000]);
        ram.0[0x200..0x200 + code.len()].copy_from_slice(code);
        let mut cpu = Spc700::new();
        cpu.pc = 0x200;
        cpu.psw = 0;
        setup(&mut cpu, &mut ram);
        let mut cycles = 0;
        while (0x200..0x200 + code.len() as u16).contains(&cpu.pc) && !cpu.halted {
            cycles += cpu.step(&mut ram);
        }
        (cpu, ram, cycles)
    }

    #[test]
    fn every_opcode_runs() {
        for op in 0..=255u8 {
            let (_, _, cycles) = run(&[op, 0x10, 0x02], |c, _| c.x = 3);
            assert!(cycles >= 2, "{op:02x}");
        }
    }

    #[test]
    fn adc_and_sbc_flags() {
        // mov a,#$0f ; adc a,#$01 => $10, H set
        let (c, _, _) = run(&[0xE8, 0x0F, 0x88, 0x01], |_, _| {});
        assert_eq!((c.a, c.psw & (H | C | V | Z | N)), (0x10, H));
        // mov a,#$7f ; adc a,#$01 => $80, V N H
        let (c, _, _) = run(&[0xE8, 0x7F, 0x88, 0x01], |_, _| {});
        assert_eq!((c.a, c.psw & (H | C | V | Z | N)), (0x80, H | V | N));
        // mov a,#$ff ; adc a,#$01 => $00, C Z H
        let (c, _, _) = run(&[0xE8, 0xFF, 0x88, 0x01], |_, _| {});
        assert_eq!((c.a, c.psw & (H | C | V | Z | N)), (0x00, H | C | Z));
        // setc ; mov a,#$10 ; sbc a,#$01 => $0f, C set (no borrow), H clear (half borrow)
        let (c, _, _) = run(&[0x80, 0xE8, 0x10, 0xA8, 0x01], |_, _| {});
        assert_eq!((c.a, c.psw & (H | C | V | Z | N)), (0x0F, C));
        // clrc ; mov a,#$00 ; sbc a,#$00 => $ff, borrow, N
        let (c, _, _) = run(&[0x60, 0xE8, 0x00, 0xA8, 0x00], |_, _| {});
        assert_eq!((c.a, c.psw & (H | C | V | Z | N)), (0xFF, N));
    }

    #[test]
    fn cmp_leaves_memory_alone() {
        // cmp $10,#$05 with $10 = 5: Z and C, memory unchanged
        let (c, ram, cycles) = run(&[0x78, 0x05, 0x10], |_, r| r.0[0x10] = 5);
        assert_eq!((c.psw & (C | Z | N), ram.0[0x10], cycles), (C | Z, 5, 5));
    }

    #[test]
    fn mul_and_div() {
        let (c, _, cycles) = run(&[0xCF], |c, _| {
            c.y = 0x12;
            c.a = 0x34;
        });
        assert_eq!((c.ya(), cycles), (0x12 * 0x34, 9));
        // 1000 / 7 = 142 remainder 6
        let (c, _, cycles) = run(&[0x9E], |c, _| {
            c.set_ya(1000);
            c.x = 7;
        });
        assert_eq!((c.a, c.y, c.flag(V), cycles), (142, 6, false, 12));
        // The quotient overflows: Y >= X sets V, and the chip's odd result.
        let (c, _, _) = run(&[0x9E], |c, _| {
            c.set_ya(0x1234);
            c.x = 2;
        });
        assert!(c.flag(V));
        let over = 0x1234 - (2 << 9);
        assert_eq!(
            (c.a, c.y),
            ((255 - over / 254) as u8, (2 + over % 254) as u8)
        );
    }

    #[test]
    fn decimal_adjust() {
        // $19 + $28 = $41, daa => $47
        let (c, _, _) = run(&[0xE8, 0x19, 0x88, 0x28, 0xDF], |_, _| {});
        assert_eq!((c.a, c.flag(C)), (0x47, false));
        // $99 + $01 = $9a, daa => $00 with carry
        let (c, _, _) = run(&[0xE8, 0x99, 0x88, 0x01, 0xDF], |_, _| {});
        assert_eq!((c.a, c.flag(C), c.flag(Z)), (0x00, true, true));
        // setc ; $42 - $13 = $2f, das => $29
        let (c, _, _) = run(&[0x80, 0xE8, 0x42, 0xA8, 0x13, 0xBE], |_, _| {});
        assert_eq!((c.a, c.flag(C)), (0x29, true));
    }

    #[test]
    fn branch_loop_cycles() {
        // mov x,#$03 ; dec x ; bne -3  => 2 + 3 * 2 + 2 * 4 + 2
        let (c, _, cycles) = run(&[0xCD, 0x03, 0x1D, 0xD0, 0xFD], |_, _| {});
        assert_eq!((c.x, cycles), (0, 18));
        // mov y,#$02 ; dbnz y,-2 => 2 + 6 + 4
        let (_, _, cycles) = run(&[0x8D, 0x02, 0xFE, 0xFE], |_, _| {});
        assert_eq!(cycles, 12);
    }

    #[test]
    fn words_and_direct_page() {
        // setp ; incw $ff: the word wraps within page 1
        let (c, ram, _) = run(&[0x40, 0x3A, 0xFF], |_, r| {
            r.0[0x1FF] = 0xFF;
            r.0[0x100] = 0x00;
        });
        assert_eq!((ram.0[0x1FF], ram.0[0x100], c.flag(Z)), (0x00, 0x01, false));
        // addw ya,$10: $01ff + $0001 = $0200
        let (c, _, _) = run(&[0x7A, 0x10], |c, r| {
            c.set_ya(0x01FF);
            r.0[0x10] = 1;
        });
        assert_eq!((c.ya(), c.flag(C), c.flag(Z)), (0x0200, false, false));
        // subw ya,$10: $0100 - $0001 = $00ff, no borrow
        let (c, _, _) = run(&[0x9A, 0x10], |c, r| {
            c.set_ya(0x0100);
            r.0[0x10] = 1;
        });
        assert_eq!((c.ya(), c.flag(C)), (0x00FF, true));
    }

    #[test]
    fn calls_and_bits() {
        // call $0205 ; (skipped) ; ret-less target: mov a,#$7
        let (c, ram, _) = run(&[0x3F, 0x05, 0x02, 0x00, 0x00, 0xE8, 0x07], |_, _| {});
        assert_eq!(
            (c.a, c.sp, ram.0[0x1EF], ram.0[0x1EE]),
            (7, 0xED, 0x02, 0x03)
        );
        // set1 $20.3 ; bbs $20.3,+1 ; nop(skipped) ; mov1 c,$0020.3
        let (c, ram, _) = run(
            &[0x62, 0x20, 0x63, 0x20, 0x01, 0xFF, 0xAA, 0x20, 0x60],
            |_, _| {},
        );
        assert_eq!((ram.0[0x20], c.flag(C), c.halted), (0x08, true, false));
        // tset1 $0300 with A = $0f over $f0: Z clear from A - mem, memory $ff
        let (c, ram, _) = run(&[0x0E, 0x00, 0x03], |c, r| {
            c.a = 0x0F;
            r.0[0x300] = 0xF0;
        });
        assert_eq!((ram.0[0x300], c.flag(N)), (0xFF, false));
    }
}
