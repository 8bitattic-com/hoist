//! Z80 instruction decoding and lifting to IR.
//!
//! Opcode layout follows the usual octal decomposition (`xx yyy zzz`), see
//! "Decoding Z80 opcodes" (z80.info). Undocumented behaviour is from Sean
//! Young's "The Undocumented Z80 Documented", later work on MEMPTR and Q, and
//! the SingleStepTests suite.

use crate::*;
use hoist_ir::{BinOp, Builder, Exit, JumpKind, Reg, Temp};

const R8_NAMES: [&str; 8] = ["b", "c", "d", "e", "h", "l", "(hl)", "a"];
const R8_REGS: [Reg; 8] = [B, C, D, E, H, L, A /* unused for (hl) */, A];
const CC_NAMES: [&str; 8] = ["nz", "z", "nc", "c", "po", "pe", "p", "m"];
const ALU_NAMES: [&str; 8] = ["add", "adc", "sub", "sbc", "and", "xor", "or", "cp"];
const ROT_NAMES: [&str; 8] = ["rlc", "rrc", "rl", "rr", "sla", "sra", "sll", "srl"];

/// The flags and their bits in F.
const FLAGS: [(u32, Reg); 8] = [
    (7, FS),
    (6, FZ),
    (5, FY),
    (4, FH),
    (3, FX),
    (2, FP),
    (1, FN),
    (0, FC),
];

/// T-states of a machine cycle that fetches an opcode, reads or writes a
/// byte of memory, and reads or writes a port.
const FETCH: u32 = 4;
const MEMORY: u32 = 3;
const PORT: u32 = 4;

/// What HL means under the instruction's prefix.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Index {
    Hl,
    Ix,
    Iy,
}

impl Index {
    fn name(self) -> &'static str {
        match self {
            Index::Hl => "hl",
            Index::Ix => "ix",
            Index::Iy => "iy",
        }
    }
    fn halves(self) -> (Reg, Reg) {
        match self {
            Index::Hl => (H, L),
            Index::Ix => (IXH, IXL),
            Index::Iy => (IYH, IYL),
        }
    }
}

/// Register pairs. `Index` is HL, or IX or IY under a prefix.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pair {
    Bc,
    De,
    Index,
    Sp,
    Af,
}

impl Pair {
    fn rp(i: u8) -> Pair {
        [Pair::Bc, Pair::De, Pair::Index, Pair::Sp][i as usize]
    }
    fn rp2(i: u8) -> Pair {
        [Pair::Bc, Pair::De, Pair::Index, Pair::Af][i as usize]
    }
}

/// Lifting context: builder plus the instruction's address, fetched bytes
/// and machine cycles so far.
struct Cx<'a> {
    b: Builder,
    addr: u32,
    len: u32,
    fetch: &'a mut dyn FnMut(u32) -> u8,
    index: Index,
    /// T-states so far: the machine cycles are added as the instruction does them.
    t: u32,
    /// When each data access starts; see [`Timed::accesses`].
    accesses: Vec<u32>,
    /// Opcode fetches, which each add one to R.
    fetches: u32,
    /// Whether the instruction changed the flags.
    flagged: bool,
}

impl Cx<'_> {
    // ---- machine cycles ----

    fn byte(&mut self) -> u8 {
        let v = (self.fetch)((self.addr + self.len) & 0xFFFF);
        self.len += 1;
        v
    }

    /// An opcode or prefix byte: an M1 cycle.
    fn opcode(&mut self) -> u8 {
        self.t += FETCH;
        self.fetches += 1;
        self.byte()
    }

    fn imm8(&mut self) -> u8 {
        self.t += MEMORY;
        self.byte()
    }

    fn imm16(&mut self) -> u16 {
        let lo = self.imm8() as u16;
        let hi = self.imm8() as u16;
        lo | (hi << 8)
    }

    /// Internal T-states, with nothing on the bus.
    fn wait(&mut self, t: u32) {
        self.t += t;
    }

    fn load(&mut self, addr: Temp) -> Temp {
        self.accesses.push(self.t);
        self.t += MEMORY;
        self.b.load(addr)
    }

    fn store(&mut self, addr: Temp, v: Temp) {
        self.accesses.push(self.t);
        self.t += MEMORY;
        self.b.store(addr, v);
    }

    fn port_in(&mut self, port: Temp) -> Temp {
        self.accesses.push(self.t);
        self.t += PORT;
        self.b.call(IN, &[port])
    }

    fn port_out(&mut self, port: Temp, v: Temp) {
        self.accesses.push(self.t);
        self.t += PORT;
        let v = self.b.and_k(v, 0xFF);
        self.b.call(OUT, &[port, v]);
    }

    fn next_pc(&self) -> u32 {
        (self.addr + self.len) & 0xFFFF
    }

    // ---- registers ----

    fn r8_name(&self, i: u8) -> &'static str {
        match (self.index, i) {
            (Index::Ix, 4) => "ixh",
            (Index::Ix, 5) => "ixl",
            (Index::Iy, 4) => "iyh",
            (Index::Iy, 5) => "iyl",
            _ => R8_NAMES[i as usize],
        }
    }

    /// Register `r8[i]`, where H and L are the index register's halves.
    fn r8(&self, i: u8) -> Reg {
        match i {
            4 => self.index.halves().0,
            5 => self.index.halves().1,
            _ => R8_REGS[i as usize],
        }
    }

    fn pair_name(&self, p: Pair) -> &'static str {
        match p {
            Pair::Bc => "bc",
            Pair::De => "de",
            Pair::Index => self.index.name(),
            Pair::Sp => "sp",
            Pair::Af => "af",
        }
    }

    fn get_halves(&mut self, (hr, lr): (Reg, Reg)) -> Temp {
        let hi = self.b.get(hr);
        let lo = self.b.get(lr);
        let hi = self.b.shl_k(hi, 8);
        self.b.or(hi, lo)
    }

    fn set_halves(&mut self, (hr, lr): (Reg, Reg), v: Temp) {
        let hi = self.b.shr_k(v, 8);
        self.b.set(hr, hi);
        self.b.set(lr, v);
    }

    fn get16(&mut self, p: Pair) -> Temp {
        match p {
            Pair::Bc => self.get_halves((B, C)),
            Pair::De => self.get_halves((D, E)),
            Pair::Index => self.get_halves(self.index.halves()),
            Pair::Sp => self.b.get(SP),
            Pair::Af => {
                let a = self.b.get(A);
                let f = self.pack_f();
                let hi = self.b.shl_k(a, 8);
                self.b.or(hi, f)
            }
        }
    }

    fn set16(&mut self, p: Pair, v: Temp) {
        match p {
            Pair::Bc => self.set_halves((B, C), v),
            Pair::De => self.set_halves((D, E), v),
            Pair::Index => self.set_halves(self.index.halves(), v),
            Pair::Sp => self.b.set(SP, v),
            Pair::Af => {
                let a = self.b.shr_k(v, 8);
                self.b.set(A, a);
                for (bit, reg) in FLAGS {
                    let f = self.b.shr_k(v, bit);
                    self.b.set(reg, f); // register mask keeps bit 0
                }
            }
        }
    }

    fn pack_f(&mut self) -> Temp {
        let mut acc = self.b.konst(0);
        for (bit, reg) in FLAGS {
            let f = self.b.get(reg);
            let f = self.b.shl_k(f, bit);
            acc = self.b.or(acc, f);
        }
        acc
    }

    fn hl(&mut self) -> Temp {
        self.get_halves((H, L))
    }

    fn inc16(&mut self, v: Temp, by: u32) -> Temp {
        let r = self.b.add_k(v, by & 0xFFFF);
        self.b.and_k(r, 0xFFFF)
    }

    // ---- MEMPTR ----

    /// Leave `v + by` in MEMPTR.
    fn wz_from(&mut self, v: Temp, by: u32) {
        let r = self.b.add_k(v, by);
        self.b.set(WZ, r);
    }

    /// MEMPTR after a store of A at `addr`: A above the low byte of `addr + 1`.
    fn wz_stored_a(&mut self, addr: Temp) {
        let lo = self.b.add_k(addr, 1);
        let lo = self.b.and_k(lo, 0xFF);
        let a = self.b.get(A);
        let hi = self.b.shl_k(a, 8);
        let r = self.b.or(hi, lo);
        self.b.set(WZ, r);
    }

    // ---- operands in memory ----

    /// The address `(hl)` stands for: HL itself or, under a prefix, IX or IY
    /// plus the displacement byte fetched here. `wait` is the T-states spent
    /// adding it, which come after the byte.
    fn indexed(&mut self, wait: u32) -> (Temp, String) {
        if self.index == Index::Hl {
            return (self.hl(), "(hl)".into());
        }
        let d = self.imm8() as i8;
        self.wait(wait);
        (self.displaced(d), self.displaced_name(d))
    }

    /// The index register plus `d`, left in MEMPTR too.
    fn displaced(&mut self, d: i8) -> Temp {
        let base = self.get16(Pair::Index);
        let at = self.inc16(base, d as i32 as u32);
        self.b.set(WZ, at);
        at
    }

    fn displaced_name(&self, d: i8) -> String {
        let sign = if d < 0 { '-' } else { '+' };
        format!("({}{sign}${:02x})", self.index.name(), d.unsigned_abs())
    }

    // ---- flags ----

    fn set_flag(&mut self, reg: Reg, v: Temp) {
        self.flagged = true;
        self.b.set(reg, v);
    }

    fn set_flag_k(&mut self, reg: Reg, v: u32) {
        self.flagged = true;
        self.b.set_const(reg, v);
    }

    /// `reg` from bit `bit` of `v`.
    fn flag_bit(&mut self, reg: Reg, v: Temp, bit: u32) {
        let f = self.b.shr_k(v, bit);
        let f = self.b.and_k(f, 1);
        self.set_flag(reg, f);
    }

    /// The undocumented flags, copies of bits 5 and 3 of `v`.
    fn yx(&mut self, v: Temp) {
        self.flag_bit(FY, v, 5);
        self.flag_bit(FX, v, 3);
    }

    /// S, Z, Y and X from the byte `r`.
    fn szyx(&mut self, r: Temp) {
        self.flag_bit(FS, r, 7);
        let m = self.b.and_k(r, 0xFF);
        let z = self.b.is_zero(m);
        self.set_flag(FZ, z);
        self.yx(r);
    }

    /// 1 if the byte `v` has an even number of bits set.
    fn parity(&mut self, v: Temp) -> Temp {
        let hi = self.b.shr_k(v, 4);
        let x = self.b.xor(v, hi);
        let x = self.b.and_k(x, 0xF);
        // Bit n: whether n has an even number of bits set.
        let table = self.b.konst(0x9669);
        let p = self.b.bin(BinOp::Shr, table, x);
        self.b.and_k(p, 1)
    }

    fn set_parity(&mut self, v: Temp) {
        let p = self.parity(v);
        self.set_flag(FP, p);
    }

    fn cond(&mut self, cc: u8) -> Temp {
        let f = self.b.get([FZ, FC, FP, FS][(cc >> 1) as usize]);
        if cc & 1 != 0 { f } else { self.b.not1(f) }
    }

    // ---- stack ----

    /// The high byte goes first, to SP - 1.
    fn push16(&mut self, v: Temp) {
        let sp = self.b.get(SP);
        let hi_at = self.inc16(sp, 0xFFFF);
        let hi = self.b.shr_k(v, 8);
        self.store(hi_at, hi);
        let sp = self.inc16(sp, 0xFFFE);
        self.store(sp, v);
        self.b.set(SP, sp);
    }

    fn pop16(&mut self) -> Temp {
        let sp = self.b.get(SP);
        let v = self.load16(sp);
        let sp2 = self.b.add_k(sp, 2);
        self.b.set(SP, sp2);
        v
    }

    /// 16-bit accesses as two byte accesses, so the address wraps at 0xFFFF.
    fn load16(&mut self, addr: Temp) -> Temp {
        let lo = self.load(addr);
        let a1 = self.inc16(addr, 1);
        let hi = self.load(a1);
        let hi = self.b.shl_k(hi, 8);
        self.b.or(hi, lo)
    }

    fn store16(&mut self, addr: Temp, v: Temp) {
        self.store(addr, v);
        let a1 = self.inc16(addr, 1);
        let hi = self.b.shr_k(v, 8);
        self.store(a1, hi);
    }

    // ---- ALU ----

    /// `A <- A op x` for the eight ALU operations (CP leaves A alone).
    fn alu(&mut self, op: u8, x: Temp) {
        let a = self.b.get(A);
        match op {
            0 | 1 => {
                // ADD, ADC
                let r = self.b.add(a, x);
                let r = if op == 1 {
                    let c = self.b.get(FC);
                    self.b.add(r, c)
                } else {
                    r
                };
                self.b.set(A, r);
                self.szyx(r);
                self.carries(a, x, r, 8);
                // Overflow: both operands' signs differ from the result's.
                let ar = self.b.xor(a, r);
                let xr = self.b.xor(x, r);
                let v = self.b.and(ar, xr);
                self.flag_bit(FP, v, 7);
                self.set_flag_k(FN, 0);
            }
            2 | 3 | 7 => {
                // SUB, SBC, CP
                let r = self.b.sub(a, x);
                let r = if op == 3 {
                    let c = self.b.get(FC);
                    self.b.sub(r, c)
                } else {
                    r
                };
                self.sub_flags(a, x, r);
                self.carries(a, x, r, 8);
                if op == 7 {
                    // CP's undocumented flags are the operand's.
                    self.yx(x);
                } else {
                    self.b.set(A, r);
                }
            }
            _ => {
                // AND, XOR, OR
                let bop = [BinOp::And, BinOp::Xor, BinOp::Or][(op - 4) as usize];
                let r = self.b.bin(bop, a, x);
                self.b.set(A, r);
                self.szyx(r);
                self.set_parity(r);
                self.set_flag_k(FH, (op == 4) as u32);
                self.set_flag_k(FN, 0);
                self.set_flag_k(FC, 0);
            }
        }
    }

    /// Every flag but H and C after `r = a - x`.
    fn sub_flags(&mut self, a: Temp, x: Temp, r: Temp) {
        self.szyx(r);
        // Overflow: the operands' signs differ, and the result's from A's.
        let ax = self.b.xor(a, x);
        let ar = self.b.xor(a, r);
        let v = self.b.and(ax, ar);
        self.flag_bit(FP, v, 7);
        self.set_flag_k(FN, 1);
    }

    /// H and C after `r = a ± x` on `bits`-bit values, with `r` not masked:
    /// the carries (or borrows) into bits `bits - 4` and `bits`.
    fn carries(&mut self, a: Temp, x: Temp, r: Temp, bits: u32) {
        let c = self.b.xor(a, x);
        let c = self.b.xor(c, r);
        self.flag_bit(FH, c, bits - 4);
        self.flag_bit(FC, r, bits);
    }

    /// A rotate or shift. Returns the byte and sets C; H and N are 0.
    fn rot(&mut self, op: u8, v: Temp) -> Temp {
        let bit7 = self.b.shr_k(v, 7);
        let bit0 = self.b.and_k(v, 1);
        let left = self.b.shl_k(v, 1);
        let right = self.b.shr_k(v, 1);
        let (r, c) = match op {
            0 => (self.b.or(left, bit7), bit7), // RLC
            1 => {
                // RRC
                let t = self.b.shl_k(bit0, 7);
                (self.b.or(right, t), bit0)
            }
            2 => {
                // RL
                let cf = self.b.get(FC);
                (self.b.or(left, cf), bit7)
            }
            3 => {
                // RR
                let cf = self.b.get(FC);
                let t = self.b.shl_k(cf, 7);
                (self.b.or(right, t), bit0)
            }
            4 => (left, bit7), // SLA
            5 => {
                // SRA
                let top = self.b.and_k(v, 0x80);
                (self.b.or(right, top), bit0)
            }
            // SLL, undocumented: shifts a 1 in.
            6 => (self.b.bin_k(BinOp::Or, left, 1), bit7),
            _ => (right, bit0), // SRL
        };
        self.set_flag(FC, c);
        self.set_flag_k(FH, 0);
        self.set_flag_k(FN, 0);
        self.b.and_k(r, 0xFF)
    }

    // ---- the end ----

    /// Close the instruction. Its cycles are those counted so far, less
    /// `taken`: what a taken branch adds.
    fn finish_taken(mut self, asm: String, exit: Exit, taken: u32) -> Timed {
        let r = self.b.get(R);
        let r = self.b.add_k(r, self.fetches);
        self.b.set(R, r);
        self.b.set_const(Q, self.flagged as u32);
        let cycles = self.t - taken;
        Timed {
            inst: self.b.finish(self.addr, self.len, cycles, asm, exit),
            accesses: self.accesses,
        }
    }

    fn finish(self, asm: impl Into<String>, exit: Exit) -> Timed {
        self.finish_taken(asm.into(), exit, 0)
    }

    fn next(self, asm: impl Into<String>) -> Timed {
        self.finish(asm, Exit::Next)
    }

    /// End with a transfer to `target` when `cond` holds, which took the
    /// T-states since `from`.
    fn branch(self, asm: String, cond: Temp, target: Temp, kind: JumpKind, from: u32) -> Timed {
        let taken_cycles = self.t - from;
        let exit = Exit::Branch {
            cond,
            target,
            kind,
            taken_cycles,
        };
        self.finish_taken(asm, exit, taken_cycles)
    }
}

fn hex8(v: u8) -> String {
    format!("${v:02x}")
}

fn hex16(v: u16) -> String {
    format!("${v:04x}")
}

fn start(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Cx<'_> {
    Cx {
        b: Builder::new(),
        addr,
        len: 0,
        fetch,
        index: Index::Hl,
        t: 0,
        accesses: Vec::new(),
        fetches: 0,
        flagged: false,
    }
}

pub(crate) fn lift(addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Timed {
    let cx = start(addr, fetch);
    decode(cx)
}

/// The CPU accepting a maskable interrupt; see [`Z80::interrupt`].
pub(crate) fn interrupt(pc: u32, im: u32, data: u8) -> Timed {
    let fetch = &mut |_| data;
    // As if the byte the device gives were an instruction's before `pc`.
    let mut cx = start(pc.wrapping_sub(1) & 0xFFFF, fetch);
    cx.b.set_const(IFF1, 0);
    cx.b.set_const(IFF2, 0);
    // Acknowledging takes two T-states more than fetching an opcode.
    cx.wait(2);
    if im == 0 {
        return decode(cx);
    }
    let _ = cx.opcode();
    cx.wait(1);
    let ret = cx.b.konst(pc);
    cx.push16(ret);
    let target = if im == 2 {
        let i = cx.b.get(I);
        let hi = cx.b.shl_k(i, 8);
        let at = cx.b.bin_k(BinOp::Or, hi, data as u32);
        cx.load16(at)
    } else {
        cx.b.konst(IM1_VECTOR)
    };
    cx.b.set(WZ, target);
    let kind = JumpKind::Call { ret: pc };
    cx.finish("interrupt", Exit::Jump { target, kind })
}

/// The CPU accepting an NMI; see [`Z80::nmi`].
pub(crate) fn nmi(pc: u32) -> Timed {
    let fetch = &mut |_| 0;
    let mut cx = start(pc.wrapping_sub(1) & 0xFFFF, fetch);
    let _ = cx.opcode();
    cx.wait(1);
    cx.b.set_const(IFF1, 0);
    let ret = cx.b.konst(pc);
    cx.push16(ret);
    cx.b.set_const(WZ, NMI_VECTOR);
    let exit = cx.b.jump_to(NMI_VECTOR, JumpKind::Call { ret: pc });
    cx.finish("nmi", exit)
}

fn decode(mut cx: Cx<'_>) -> Timed {
    let mut op = cx.opcode();
    if op == 0xDD || op == 0xFD {
        let at = cx.next_pc();
        let next = (cx.fetch)(at);
        if matches!(next, 0xDD | 0xED | 0xFD) {
            // The next prefix replaces this one, which only takes its time.
            // No interrupt is accepted between them, as after `EI`.
            cx.b.set_const(EI_PENDING, 1);
            return cx.next(format!("prefix {}", hex8(op)));
        }
        cx.index = if op == 0xDD { Index::Ix } else { Index::Iy };
        if next == 0xCB {
            return lift_indexed_cb(cx);
        }
        op = cx.opcode();
    }
    match op {
        0xCB => lift_cb(cx),
        0xED => lift_ed(cx),
        _ => lift_main(cx, op),
    }
}

fn lift_main(mut cx: Cx<'_>, op: u8) -> Timed {
    let x = op >> 6;
    let y = (op >> 3) & 7;
    let z = op & 7;
    match x {
        0 => lift_x0(cx, y, z),
        1 => {
            if op == 0x76 {
                return cx.finish("halt", Exit::Halt);
            }
            // LD r8,r8. Beside (IX+d), H and L are themselves.
            if z == 6 {
                let (at, name) = cx.indexed(5);
                let v = cx.load(at);
                cx.b.set(R8_REGS[y as usize], v);
                cx.next(format!("ld {},{name}", R8_NAMES[y as usize]))
            } else if y == 6 {
                let (at, name) = cx.indexed(5);
                let v = cx.b.get(R8_REGS[z as usize]);
                cx.store(at, v);
                cx.next(format!("ld {name},{}", R8_NAMES[z as usize]))
            } else {
                let v = cx.b.get(cx.r8(z));
                cx.b.set(cx.r8(y), v);
                let asm = format!("ld {},{}", cx.r8_name(y), cx.r8_name(z));
                cx.next(asm)
            }
        }
        2 => {
            let (v, name) = if z == 6 {
                let (at, name) = cx.indexed(5);
                (cx.load(at), name)
            } else {
                (cx.b.get(cx.r8(z)), cx.r8_name(z).to_string())
            };
            cx.alu(y, v);
            cx.next(format!("{} a,{name}", ALU_NAMES[y as usize]))
        }
        _ => lift_x3(cx, y, z),
    }
}

fn lift_x0(mut cx: Cx<'_>, y: u8, z: u8) -> Timed {
    let p = y >> 1;
    let q = y & 1;
    match z {
        0 => match y {
            0 => cx.next("nop"),
            1 => {
                // EX AF,AF'
                let af = cx.get16(Pair::Af);
                let other = cx.b.get(AF2);
                cx.set16(Pair::Af, other);
                cx.b.set(AF2, af);
                cx.next("ex af,af'")
            }
            _ => {
                // DJNZ e8 / JR e8 / JR cc,e8
                if y == 2 {
                    cx.wait(1);
                }
                let e = cx.imm8() as i8;
                let target = cx.next_pc().wrapping_add(e as i32 as u32) & 0xFFFF;
                let t = cx.b.konst(target);
                let to = hex16(target as u16);
                let (cond, asm) = match y {
                    2 => {
                        let b = cx.b.get(B);
                        let b = cx.b.bin_k(BinOp::Sub, b, 1);
                        cx.b.set(B, b);
                        let left = cx.b.and_k(b, 0xFF);
                        let done = cx.b.is_zero(left);
                        (Some(cx.b.not1(done)), format!("djnz {to}"))
                    }
                    3 => (None, format!("jr {to}")),
                    _ => {
                        let cc = y - 4;
                        (
                            Some(cx.cond(cc)),
                            format!("jr {},{to}", CC_NAMES[cc as usize]),
                        )
                    }
                };
                let from = cx.t;
                cx.wait(5);
                let Some(cond) = cond else {
                    cx.b.set(WZ, t);
                    let kind = JumpKind::Jump;
                    return cx.finish(asm, Exit::Jump { target: t, kind });
                };
                cx.b.begin_if(cond);
                cx.b.set(WZ, t);
                cx.b.end_if();
                cx.branch(asm, cond, t, JumpKind::Jump, from)
            }
        },
        1 => {
            let rp = Pair::rp(p);
            let name = cx.pair_name(rp);
            if q == 0 {
                // LD rp,n16
                let n = cx.imm16();
                let t = cx.b.konst(n as u32);
                cx.set16(rp, t);
                cx.next(format!("ld {name},{}", hex16(n)))
            } else {
                // ADD HL,rp
                cx.wait(7);
                let a = cx.get16(Pair::Index);
                let v = cx.get16(rp);
                let r = cx.b.add(a, v);
                cx.set16(Pair::Index, r);
                cx.wz_from(a, 1);
                cx.carries(a, v, r, 16);
                cx.set_flag_k(FN, 0);
                let hi = cx.b.shr_k(r, 8);
                cx.yx(hi);
                let asm = format!("add {},{name}", cx.index.name());
                cx.next(asm)
            }
        }
        2 => match (p, q) {
            (0 | 1, 0) => {
                // LD (rp),A
                let rp = Pair::rp(p);
                let at = cx.get16(rp);
                let a = cx.b.get(A);
                cx.store(at, a);
                cx.wz_stored_a(at);
                cx.next(format!("ld ({}),a", ["bc", "de"][p as usize]))
            }
            (0 | 1, _) => {
                // LD A,(rp)
                let rp = Pair::rp(p);
                let at = cx.get16(rp);
                let v = cx.load(at);
                cx.b.set(A, v);
                cx.wz_from(at, 1);
                cx.next(format!("ld a,({})", ["bc", "de"][p as usize]))
            }
            (2, _) => {
                // LD (a16),HL / LD HL,(a16)
                let (n, at) = absolute(&mut cx);
                let name = cx.index.name();
                if q == 0 {
                    let v = cx.get16(Pair::Index);
                    cx.store16(at, v);
                    cx.wz_from(at, 1);
                    cx.next(format!("ld ({}),{name}", hex16(n)))
                } else {
                    let v = cx.load16(at);
                    cx.set16(Pair::Index, v);
                    cx.wz_from(at, 1);
                    cx.next(format!("ld {name},({})", hex16(n)))
                }
            }
            _ => {
                // LD (a16),A / LD A,(a16)
                let (n, at) = absolute(&mut cx);
                if q == 0 {
                    let a = cx.b.get(A);
                    cx.store(at, a);
                    cx.wz_stored_a(at);
                    cx.next(format!("ld ({}),a", hex16(n)))
                } else {
                    let v = cx.load(at);
                    cx.b.set(A, v);
                    cx.wz_from(at, 1);
                    cx.next(format!("ld a,({})", hex16(n)))
                }
            }
        },
        3 => {
            // INC rp / DEC rp
            cx.wait(2);
            let rp = Pair::rp(p);
            let v = cx.get16(rp);
            let r = cx.inc16(v, if q == 0 { 1 } else { 0xFFFF });
            cx.set16(rp, r);
            let name = cx.pair_name(rp);
            cx.next(format!("{} {name}", ["inc", "dec"][q as usize]))
        }
        4 | 5 => {
            // INC r8 / DEC r8
            let (at, v, name) = if y == 6 {
                let (at, name) = cx.indexed(5);
                let v = cx.load(at);
                cx.wait(1);
                (Some(at), v, name)
            } else {
                let v = cx.b.get(cx.r8(y));
                (None, v, cx.r8_name(y).to_string())
            };
            let one = cx.b.konst(1);
            let r = if z == 4 {
                cx.b.add(v, one)
            } else {
                cx.b.sub(v, one)
            };
            let r = cx.b.and_k(r, 0xFF);
            match at {
                Some(at) => cx.store(at, r),
                None => cx.b.set(cx.r8(y), r),
            }
            cx.szyx(r);
            let h = cx.b.xor(v, r);
            cx.flag_bit(FH, h, 4);
            // Overflow: 0x7F became 0x80, or 0x80 became 0x7F.
            let v = cx.b.bin_k(BinOp::Eq, r, if z == 4 { 0x80 } else { 0x7F });
            cx.set_flag(FP, v);
            cx.set_flag_k(FN, (z == 5) as u32);
            cx.next(format!("{} {name}", ["inc", "dec"][(z - 4) as usize]))
        }
        6 => {
            // LD r8,n8
            if y == 6 {
                // The displacement is added while the byte after it is read.
                let (at, name) = cx.indexed(0);
                let n = cx.imm8();
                if cx.index != Index::Hl {
                    cx.wait(2);
                }
                let t = cx.b.konst(n as u32);
                cx.store(at, t);
                cx.next(format!("ld {name},{}", hex8(n)))
            } else {
                let n = cx.imm8();
                cx.b.set_const(cx.r8(y), n as u32);
                let name = cx.r8_name(y);
                cx.next(format!("ld {name},{}", hex8(n)))
            }
        }
        _ => lift_acc_misc(cx, y),
    }
}

/// An `a16` operand, as text and as the address.
fn absolute(cx: &mut Cx<'_>) -> (u16, Temp) {
    let n = cx.imm16();
    (n, cx.b.konst(n as u32))
}

/// RLCA, RRCA, RLA, RRA, DAA, CPL, SCF, CCF.
fn lift_acc_misc(mut cx: Cx<'_>, y: u8) -> Timed {
    let names = ["rlca", "rrca", "rla", "rra", "daa", "cpl", "scf", "ccf"];
    let a = cx.b.get(A);
    match y {
        0..=3 => {
            let r = cx.rot(y, a);
            cx.b.set(A, r);
            cx.yx(r);
        }
        4 => {
            // DAA
            let n = cx.b.get(FN);
            let h = cx.b.get(FH);
            let c = cx.b.get(FC);
            let gt99 = cx.b.bin_k(BinOp::GtU, a, 0x99);
            let lo = cx.b.and_k(a, 0xF);
            let lo_gt9 = cx.b.bin_k(BinOp::GtU, lo, 9);
            let hi = cx.b.or(c, gt99);
            let lo = cx.b.or(h, lo_gt9);
            let k60 = cx.b.konst(0x60);
            let k06 = cx.b.konst(0x06);
            let k0 = cx.b.konst(0);
            let o_hi = cx.b.select(hi, k60, k0);
            let o_lo = cx.b.select(lo, k06, k0);
            let off = cx.b.or(o_hi, o_lo);
            let plus = cx.b.add(a, off);
            let minus = cx.b.sub(a, off);
            let r = cx.b.select(n, minus, plus);
            let r = cx.b.and_k(r, 0xFF);
            cx.b.set(A, r);
            cx.szyx(r);
            cx.set_parity(r);
            let half = cx.b.xor(a, r);
            cx.flag_bit(FH, half, 4);
            cx.set_flag(FC, hi);
        }
        5 => {
            let r = cx.b.bin_k(BinOp::Xor, a, 0xFF);
            cx.b.set(A, r);
            cx.set_flag_k(FH, 1);
            cx.set_flag_k(FN, 1);
            cx.yx(r);
        }
        _ => {
            // Y and X are A's bits or, unless the last instruction changed
            // the flags, those that were set already too. A prefix counts as
            // an instruction that didn't.
            let q = if cx.index == Index::Hl {
                cx.b.get(Q)
            } else {
                cx.b.konst(0)
            };
            let keep = cx.b.not1(q);
            for (reg, bit) in [(FY, 5), (FX, 3)] {
                let old = cx.b.get(reg);
                let old = cx.b.and(old, keep);
                let new = cx.b.shr_k(a, bit);
                let new = cx.b.and_k(new, 1);
                let f = cx.b.or(old, new);
                cx.set_flag(reg, f);
            }
            if y == 6 {
                cx.set_flag_k(FC, 1);
                cx.set_flag_k(FH, 0);
            } else {
                let c = cx.b.get(FC);
                let nc = cx.b.not1(c);
                cx.set_flag(FC, nc);
                cx.set_flag(FH, c);
            }
            cx.set_flag_k(FN, 0);
        }
    }
    cx.next(names[y as usize])
}

fn lift_x3(mut cx: Cx<'_>, y: u8, z: u8) -> Timed {
    let p = y >> 1;
    let q = y & 1;
    match z {
        0 => {
            // RET cc: pop and jump only when the condition holds.
            cx.wait(1);
            let c = cx.cond(y);
            let target = cx.b.temp();
            let from = cx.t;
            cx.b.begin_if(c);
            let v = cx.pop16();
            cx.b.assign(target, v);
            cx.b.set(WZ, v);
            cx.b.end_if();
            let asm = format!("ret {}", CC_NAMES[y as usize]);
            cx.branch(asm, c, target, JumpKind::Return, from)
        }
        1 => match (p, q) {
            (_, 0) => {
                // POP rp2
                let rp = Pair::rp2(p);
                let v = cx.pop16();
                cx.set16(rp, v);
                let name = cx.pair_name(rp);
                cx.next(format!("pop {name}"))
            }
            (0, _) => {
                let target = cx.pop16();
                cx.b.set(WZ, target);
                let kind = JumpKind::Return;
                cx.finish("ret", Exit::Jump { target, kind })
            }
            (1, _) => {
                for (pair, other) in [((B, C), BC2), ((D, E), DE2), ((H, L), HL2)] {
                    let v = cx.get_halves(pair);
                    let o = cx.b.get(other);
                    cx.set_halves(pair, o);
                    cx.b.set(other, v);
                }
                cx.next("exx")
            }
            (2, _) => {
                let target = cx.get16(Pair::Index);
                let asm = format!("jp ({})", cx.index.name());
                let kind = JumpKind::Jump;
                cx.finish(asm, Exit::Jump { target, kind })
            }
            _ => {
                cx.wait(2);
                let v = cx.get16(Pair::Index);
                cx.b.set(SP, v);
                let asm = format!("ld sp,{}", cx.index.name());
                cx.next(asm)
            }
        },
        2 => {
            // JP cc,a16
            let (n, t) = absolute(&mut cx);
            let c = cx.cond(y);
            cx.b.set(WZ, t);
            let from = cx.t;
            let asm = format!("jp {},{}", CC_NAMES[y as usize], hex16(n));
            cx.branch(asm, c, t, JumpKind::Jump, from)
        }
        3 => match y {
            0 => {
                let (n, target) = absolute(&mut cx);
                cx.b.set(WZ, target);
                let kind = JumpKind::Jump;
                cx.finish(format!("jp {}", hex16(n)), Exit::Jump { target, kind })
            }
            1 => unreachable!("the CB prefix"),
            2 => {
                // OUT (n8),A
                let n = cx.imm8();
                let a = cx.b.get(A);
                let hi = cx.b.shl_k(a, 8);
                let port = cx.b.bin_k(BinOp::Or, hi, n as u32);
                cx.port_out(port, a);
                cx.wz_stored_a(port);
                cx.next(format!("out ({}),a", hex8(n)))
            }
            3 => {
                // IN A,(n8)
                let n = cx.imm8();
                let a = cx.b.get(A);
                let hi = cx.b.shl_k(a, 8);
                let port = cx.b.bin_k(BinOp::Or, hi, n as u32);
                let v = cx.port_in(port);
                cx.b.set(A, v);
                cx.wz_from(port, 1);
                cx.next(format!("in a,({})", hex8(n)))
            }
            4 => {
                // EX (SP),HL
                let sp = cx.b.get(SP);
                let v = cx.load16(sp);
                cx.wait(1);
                let old = cx.get16(Pair::Index);
                let hi_at = cx.inc16(sp, 1);
                let hi = cx.b.shr_k(old, 8);
                cx.store(hi_at, hi);
                cx.store(sp, old);
                cx.wait(2);
                cx.set16(Pair::Index, v);
                cx.b.set(WZ, v);
                let asm = format!("ex (sp),{}", cx.index.name());
                cx.next(asm)
            }
            5 => {
                // EX DE,HL, whatever the prefix
                let de = cx.get_halves((D, E));
                let hl = cx.get_halves((H, L));
                cx.set_halves((D, E), hl);
                cx.set_halves((H, L), de);
                cx.next("ex de,hl")
            }
            6 => {
                cx.b.set_const(IFF1, 0);
                cx.b.set_const(IFF2, 0);
                cx.next("di")
            }
            _ => {
                cx.b.set_const(IFF1, 1);
                cx.b.set_const(IFF2, 1);
                cx.b.set_const(EI_PENDING, 1);
                cx.next("ei")
            }
        },
        4 => {
            // CALL cc,a16
            let (n, t) = absolute(&mut cx);
            let ret = cx.next_pc();
            let c = cx.cond(y);
            cx.b.set(WZ, t);
            let from = cx.t;
            cx.b.begin_if(c);
            cx.wait(1);
            let r = cx.b.konst(ret);
            cx.push16(r);
            cx.b.end_if();
            let asm = format!("call {},{}", CC_NAMES[y as usize], hex16(n));
            cx.branch(asm, c, t, JumpKind::Call { ret }, from)
        }
        5 => {
            if q == 0 {
                cx.wait(1);
                let rp = Pair::rp2(p);
                let v = cx.get16(rp);
                cx.push16(v);
                let name = cx.pair_name(rp);
                cx.next(format!("push {name}"))
            } else {
                assert!(p == 0, "a prefix");
                let (n, target) = absolute(&mut cx);
                cx.wait(1);
                call(cx, target, format!("call {}", hex16(n)))
            }
        }
        6 => {
            let n = cx.imm8();
            let v = cx.b.konst(n as u32);
            cx.alu(y, v);
            cx.next(format!("{} a,{}", ALU_NAMES[y as usize], hex8(n)))
        }
        _ => {
            // RST
            cx.wait(1);
            let target = cx.b.konst(y as u32 * 8);
            call(cx, target, format!("rst ${:02x}", y * 8))
        }
    }
}

/// Push the address after the instruction and go to `target`.
fn call(mut cx: Cx<'_>, target: Temp, asm: String) -> Timed {
    let ret = cx.next_pc();
    let r = cx.b.konst(ret);
    cx.push16(r);
    cx.b.set(WZ, target);
    let kind = JumpKind::Call { ret };
    cx.finish(asm, Exit::Jump { target, kind })
}

/// The flags of `BIT n` on `v`, with Y and X from `from`.
fn bit(cx: &mut Cx<'_>, n: u8, v: Temp, from: Temp) {
    let s = cx.b.shr_k(v, n as u32);
    let s = cx.b.and_k(s, 1);
    let z = cx.b.is_zero(s);
    cx.set_flag(FZ, z);
    cx.set_flag(FP, z);
    if n == 7 {
        cx.set_flag(FS, s);
    } else {
        cx.set_flag_k(FS, 0);
    }
    cx.set_flag_k(FH, 1);
    cx.set_flag_k(FN, 0);
    cx.yx(from);
}

/// Rotates and shifts, `RES` and `SET` on `v`: the byte to write back, and
/// the instruction's name.
fn modify(cx: &mut Cx<'_>, op: u8, v: Temp) -> (Temp, String) {
    let y = (op >> 3) & 7;
    match op >> 6 {
        0 => {
            let r = cx.rot(y, v);
            cx.szyx(r);
            cx.set_parity(r);
            (r, format!("{} ", ROT_NAMES[y as usize]))
        }
        2 => (cx.b.and_k(v, !(1u32 << y) & 0xFF), format!("res {y},")),
        _ => (cx.b.bin_k(BinOp::Or, v, 1 << y), format!("set {y},")),
    }
}

fn lift_cb(mut cx: Cx<'_>) -> Timed {
    let op = cx.opcode();
    let y = (op >> 3) & 7;
    let z = op & 7;
    let name = R8_NAMES[z as usize];
    let at = (z == 6).then(|| cx.hl());
    let v = match at {
        Some(at) => {
            let v = cx.load(at);
            cx.wait(1);
            v
        }
        None => cx.b.get(R8_REGS[z as usize]),
    };
    if op >> 6 == 1 {
        // On (HL), Y and X come from MEMPTR's high byte.
        let from = if z == 6 {
            let wz = cx.b.get(WZ);
            cx.b.shr_k(wz, 8)
        } else {
            v
        };
        bit(&mut cx, y, v, from);
        return cx.next(format!("bit {y},{name}"));
    }
    let (r, asm) = modify(&mut cx, op, v);
    match at {
        Some(at) => cx.store(at, r),
        None => cx.b.set(R8_REGS[z as usize], r),
    }
    cx.next(asm + name)
}

/// `DD CB d op` and `FD CB d op`. The undocumented forms with a register
/// field other than 6 leave the byte written in that register as well.
fn lift_indexed_cb(mut cx: Cx<'_>) -> Timed {
    let _ = cx.opcode();
    let d = cx.imm8() as i8;
    // Not an opcode fetch: R doesn't count it.
    let op = cx.imm8();
    cx.wait(2);
    let y = (op >> 3) & 7;
    let z = op & 7;
    let at = cx.displaced(d);
    let name = cx.displaced_name(d);
    let v = cx.load(at);
    cx.wait(1);
    if op >> 6 == 1 {
        let from = cx.b.shr_k(at, 8);
        bit(&mut cx, y, v, from);
        return cx.next(format!("bit {y},{name}"));
    }
    let (r, mut asm) = modify(&mut cx, op, v);
    cx.store(at, r);
    asm.push_str(&name);
    if z != 6 {
        cx.b.set(R8_REGS[z as usize], r);
        asm = format!("{asm},{}", R8_NAMES[z as usize]);
    }
    cx.next(asm)
}

fn lift_ed(mut cx: Cx<'_>) -> Timed {
    // A DD or FD before ED is its own instruction, so this is never indexed.
    let op = cx.opcode();
    let y = (op >> 3) & 7;
    let z = op & 7;
    let p = y >> 1;
    let q = y & 1;
    match op >> 6 {
        1 => {}
        2 if y >= 4 && z < 4 => return lift_block(cx, y, z),
        _ => return cx.next(format!("nop ; ed {}", hex8(op))),
    }
    match z {
        0 => {
            // IN r8,(C); y = 6 only sets the flags
            let port = cx.get16(Pair::Bc);
            let v = cx.port_in(port);
            cx.wz_from(port, 1);
            cx.szyx(v);
            cx.set_parity(v);
            cx.set_flag_k(FH, 0);
            cx.set_flag_k(FN, 0);
            if y == 6 {
                return cx.next("in (c)");
            }
            cx.b.set(R8_REGS[y as usize], v);
            cx.next(format!("in {},(c)", R8_NAMES[y as usize]))
        }
        1 => {
            // OUT (C),r8; y = 6 writes 0 on an NMOS Z80
            let port = cx.get16(Pair::Bc);
            let (v, name) = if y == 6 {
                (cx.b.konst(0), "0")
            } else {
                (cx.b.get(R8_REGS[y as usize]), R8_NAMES[y as usize])
            };
            cx.port_out(port, v);
            cx.wz_from(port, 1);
            cx.next(format!("out (c),{name}"))
        }
        2 => {
            // SBC HL,rp / ADC HL,rp
            cx.wait(7);
            let rp = Pair::rp(p);
            let a = cx.hl();
            let x = cx.get16(rp);
            let c = cx.b.get(FC);
            let r = if q == 0 {
                let r = cx.b.sub(a, x);
                cx.b.sub(r, c)
            } else {
                let r = cx.b.add(a, x);
                cx.b.add(r, c)
            };
            cx.wz_from(a, 1);
            cx.set_halves((H, L), r);
            let hi = cx.b.shr_k(r, 8);
            if q == 0 {
                let ah = cx.b.shr_k(a, 8);
                let xh = cx.b.shr_k(x, 8);
                cx.sub_flags(ah, xh, hi);
            } else {
                let ar = cx.b.xor(a, r);
                let xr = cx.b.xor(x, r);
                let v = cx.b.and(ar, xr);
                cx.flag_bit(FP, v, 15);
                cx.set_flag_k(FN, 0);
                cx.szyx(hi);
            }
            cx.carries(a, x, r, 16);
            let whole = cx.b.and_k(r, 0xFFFF);
            let zero = cx.b.is_zero(whole);
            cx.set_flag(FZ, zero);
            let name = cx.pair_name(rp);
            cx.next(format!("{} hl,{name}", ["sbc", "adc"][q as usize]))
        }
        3 => {
            // LD (a16),rp / LD rp,(a16)
            let rp = Pair::rp(p);
            let name = cx.pair_name(rp);
            let (n, at) = absolute(&mut cx);
            cx.wz_from(at, 1);
            if q == 0 {
                let v = cx.get16(rp);
                cx.store16(at, v);
                cx.next(format!("ld ({}),{name}", hex16(n)))
            } else {
                let v = cx.load16(at);
                cx.set16(rp, v);
                cx.next(format!("ld {name},({})", hex16(n)))
            }
        }
        4 => {
            // NEG: 0 - A
            let a = cx.b.get(A);
            cx.b.set_const(A, 0);
            cx.alu(2, a);
            cx.next("neg")
        }
        5 => {
            // RETN, and RETI, which differ only in what devices see
            let target = cx.pop16();
            cx.b.set(WZ, target);
            let iff2 = cx.b.get(IFF2);
            cx.b.set(IFF1, iff2);
            let kind = JumpKind::ReturnFromInterrupt;
            let asm = if y == 1 { "reti" } else { "retn" };
            cx.finish(asm, Exit::Jump { target, kind })
        }
        6 => {
            let im = [0, 0, 1, 2][(y & 3) as usize];
            cx.b.set_const(IM, im);
            cx.next(format!("im {im}"))
        }
        _ => match y {
            0..=3 => {
                // LD I,A / LD R,A / LD A,I / LD A,R
                cx.wait(1);
                if y < 2 {
                    let a = cx.b.get(A);
                    if y == 0 {
                        cx.b.set(I, a);
                        return cx.next("ld i,a");
                    }
                    // R has counted this instruction's own fetches by now.
                    let r7 = cx.b.shr_k(a, 7);
                    cx.b.set(R7, r7);
                    cx.b.set(R, a);
                    cx.fetches = 0;
                    return cx.next("ld r,a");
                }
                let v = if y == 2 {
                    cx.b.get(I)
                } else {
                    let r = cx.b.get(R);
                    let r = cx.b.add_k(r, cx.fetches);
                    let r = cx.b.and_k(r, 0x7F);
                    let r7 = cx.b.get(R7);
                    let r7 = cx.b.shl_k(r7, 7);
                    cx.b.or(r7, r)
                };
                cx.b.set(A, v);
                cx.szyx(v);
                let iff2 = cx.b.get(IFF2);
                cx.set_flag(FP, iff2);
                cx.set_flag_k(FH, 0);
                cx.set_flag_k(FN, 0);
                cx.next(if y == 2 { "ld a,i" } else { "ld a,r" })
            }
            4 | 5 => {
                // RRD / RLD: rotate the digits of A's low half and (HL)
                let at = cx.hl();
                let a = cx.b.get(A);
                let m = cx.load(at);
                cx.wait(4);
                let a_lo = cx.b.and_k(a, 0xF);
                let a_hi = cx.b.and_k(a, 0xF0);
                let (new_m, digit) = if y == 4 {
                    let hi = cx.b.shl_k(a_lo, 4);
                    let lo = cx.b.shr_k(m, 4);
                    (cx.b.or(hi, lo), cx.b.and_k(m, 0xF))
                } else {
                    let hi = cx.b.shl_k(m, 4);
                    let hi = cx.b.and_k(hi, 0xF0);
                    (cx.b.or(hi, a_lo), cx.b.shr_k(m, 4))
                };
                cx.store(at, new_m);
                let r = cx.b.or(a_hi, digit);
                cx.b.set(A, r);
                cx.wz_from(at, 1);
                cx.szyx(r);
                cx.set_parity(r);
                cx.set_flag_k(FH, 0);
                cx.set_flag_k(FN, 0);
                cx.next(if y == 4 { "rrd" } else { "rld" })
            }
            _ => cx.next(format!("nop ; ed {}", hex8(op))),
        },
    }
}

/// The block instructions: `LDI`, `CPI`, `INI`, `OUTI`, and their backward
/// and repeating forms. A repeating one is one pass at a time: it jumps back
/// to itself until it is done, so interrupts are accepted between passes.
fn lift_block(mut cx: Cx<'_>, y: u8, z: u8) -> Timed {
    let back = y & 1 != 0;
    let repeat = y >= 6;
    let step = if back { 0xFFFF } else { 1 };
    let names = [
        ["ldi", "ldd", "ldir", "lddr"],
        ["cpi", "cpd", "cpir", "cpdr"],
        ["ini", "ind", "inir", "indr"],
        ["outi", "outd", "otir", "otdr"],
    ];
    let name = names[z as usize][(y - 4) as usize];
    // Whether to go round again, were this the repeating form.
    let again = match z {
        0 | 1 => {
            let hl = cx.hl();
            let v = cx.load(hl);
            let next = cx.inc16(hl, step);
            cx.set_halves((H, L), next);
            let a = cx.b.get(A);
            let bc = cx.get16(Pair::Bc);
            let bc = cx.inc16(bc, 0xFFFF);
            cx.set16(Pair::Bc, bc);
            let done = cx.b.is_zero(bc);
            let left = cx.b.not1(done);
            // Y is bit 1 of this, X bit 3.
            let (n, again) = if z == 0 {
                let de = cx.get16(Pair::De);
                cx.store(de, v);
                let next = cx.inc16(de, step);
                cx.set16(Pair::De, next);
                cx.wait(2);
                cx.set_flag_k(FH, 0);
                cx.set_flag_k(FN, 0);
                (cx.b.add(a, v), left)
            } else {
                cx.wait(5);
                let r = cx.b.sub(a, v);
                let r = cx.b.and_k(r, 0xFF);
                let h = cx.b.xor(a, v);
                let h = cx.b.xor(h, r);
                let h = cx.b.shr_k(h, 4);
                let h = cx.b.and_k(h, 1);
                cx.flag_bit(FS, r, 7);
                let z = cx.b.is_zero(r);
                cx.set_flag(FZ, z);
                cx.set_flag(FH, h);
                cx.set_flag_k(FN, 1);
                let wz = cx.b.get(WZ);
                cx.wz_from(wz, step);
                let differs = cx.b.not1(z);
                (cx.b.sub(r, h), cx.b.and(left, differs))
            };
            cx.flag_bit(FY, n, 1);
            cx.flag_bit(FX, n, 3);
            cx.set_flag(FP, left);
            again
        }
        _ => {
            cx.wait(1);
            let bc = cx.get16(Pair::Bc);
            let b = cx.b.shr_k(bc, 8);
            let b = cx.b.bin_k(BinOp::Sub, b, 1);
            let b = cx.b.and_k(b, 0xFF);
            let hl = cx.hl();
            let next = cx.inc16(hl, step);
            let (v, k) = if z == 2 {
                let v = cx.port_in(bc);
                cx.store(hl, v);
                cx.wz_from(bc, step);
                let c = cx.b.add_k(bc, step);
                (v, cx.b.and_k(c, 0xFF))
            } else {
                let v = cx.load(hl);
                // The port's upper byte is B already counted down.
                let c = cx.b.get(C);
                let hi = cx.b.shl_k(b, 8);
                let port = cx.b.or(hi, c);
                cx.port_out(port, v);
                cx.wz_from(port, step);
                (v, cx.b.and_k(next, 0xFF))
            };
            cx.b.set(B, b);
            cx.set_halves((H, L), next);
            cx.szyx(b);
            cx.flag_bit(FN, v, 7);
            let k = cx.b.add(k, v);
            let c = cx.b.bin_k(BinOp::GtU, k, 0xFF);
            cx.set_flag(FH, c);
            cx.set_flag(FC, c);
            let k = cx.b.and_k(k, 7);
            let k = cx.b.xor(k, b);
            let p = cx.parity(k);
            cx.set_flag(FP, p);
            let done = cx.b.is_zero(b);
            let left = cx.b.not1(done);
            if repeat {
                cx.b.begin_if(left);
                repeated_io_flags(&mut cx, b, v, c, p);
                cx.b.end_if();
            }
            left
        }
    };
    if !repeat {
        return cx.next(name);
    }
    let from = cx.t;
    cx.wait(5);
    cx.b.begin_if(again);
    cx.b.set_const(WZ, cx.addr + 1);
    let pc_high = cx.b.konst(cx.addr >> 8);
    cx.yx(pc_high);
    cx.b.end_if();
    let target = cx.b.konst(cx.addr);
    cx.branch(name.into(), again, target, JumpKind::Jump, from)
}

/// How going round again changes H and P after `INIR`, `INDR`, `OTIR` and
/// `OTDR`: the CPU uses its ALU to step PC back, on top of the flags of the
/// pass (`c` and `p`) that moved the byte `v` and left B at `b`.
fn repeated_io_flags(cx: &mut Cx<'_>, b: Temp, v: Temp, c: Temp, p: Temp) {
    let negative = cx.b.shr_k(v, 7);
    let up = cx.b.add_k(b, 1);
    let down = cx.b.bin_k(BinOp::Sub, b, 1);
    let stepped = cx.b.select(negative, down, up);
    let stepped = cx.b.select(c, stepped, b);
    let low = cx.b.and_k(stepped, 7);
    let even = cx.parity(low);
    let odd = cx.b.not1(even);
    let p = cx.b.xor(p, odd);
    cx.set_flag(FP, p);
    let digit = cx.b.and_k(b, 0xF);
    let k0 = cx.b.konst(0);
    let kf = cx.b.konst(0xF);
    let edge = cx.b.select(negative, k0, kf);
    let h = cx.b.bin(BinOp::Eq, digit, edge);
    let h = cx.b.and(h, c);
    cx.set_flag(FH, h);
}
