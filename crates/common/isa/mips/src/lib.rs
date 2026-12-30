//! What the MIPS CPUs have in common, described in hoist IR: the integer
//! instructions of the two 32-bit ones (the PlayStation's R3000A and the
//! Nintendo 64's RSP), and helpers and assembly text for those and the
//! Nintendo 64's VR4300. Each CPU's own crate lifts the rest.

mod asm;

use hoist_ir::{BinOp, Builder, Exit, JumpKind, Reg, Size, Temp};

pub use asm::asm;

/// The CPU an instruction is for, where they differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    R3000,
    Rsp,
    Vr4300,
}

impl Chip {
    /// `addr` as the chip's program counter holds it: the RSP's is an
    /// offset into its 4 KiB of code.
    const fn code(self, addr: u32) -> u32 {
        match self {
            Chip::Rsp => addr & 0xFFC,
            _ => addr,
        }
    }

    /// Whether the 32-bit chips' branch number `rt` (of opcode 1) links.
    const fn links(self, rt: u32) -> bool {
        match self {
            Chip::Rsp => rt & 0x10 != 0,
            _ => rt & 0x1E == 0x10,
        }
    }
}

/// How an instruction passes control on.
#[derive(PartialEq, Eq)]
pub enum Flow {
    /// Straight after it.
    Now(Exit),
    /// After its delay slot has run.
    Delayed(Exit),
}

/// On to the next instruction.
pub const NEXT: Flow = Flow::Now(Exit::Next);
pub const ILLEGAL: Flow = Flow::Now(Exit::Illegal);

/// The exit to `target`: when `cond`, or always.
pub fn exit(cond: Option<Temp>, target: Temp, kind: JumpKind) -> Exit {
    match cond {
        Some(cond) => Exit::Branch {
            cond,
            target,
            kind,
            taken_cycles: 0,
        },
        None => Exit::Jump { target, kind },
    }
}

/// The kind of a jump that may link, to return to `ret`.
pub const fn jump_kind(link: bool, ret: u32) -> JumpKind {
    if link {
        JumpKind::Call { ret }
    } else {
        JumpKind::Jump
    }
}

/// The kind of `JR` or `JALR` (which links) to register `rs`.
pub const fn register_jump_kind(link: bool, rs: u32, ret: u32) -> JumpKind {
    match (link, rs) {
        (false, 31) => JumpKind::Return,
        _ => jump_kind(link, ret),
    }
}

/// The fields of an instruction word.
pub struct Fields {
    pub op: u32,
    pub rs: u32,
    pub rt: u32,
    pub rd: u32,
    pub sa: u32,
    pub imm: u32,
}

impl Fields {
    pub const fn of(w: u32) -> Fields {
        Fields {
            op: w >> 26,
            rs: (w >> 21) & 31,
            rt: (w >> 16) & 31,
            rd: (w >> 11) & 31,
            sa: (w >> 6) & 31,
            imm: w & 0xFFFF,
        }
    }
}

/// Where the branch `w` at `pc` goes.
pub const fn branch_target(pc: u32, w: u32) -> u32 {
    pc.wrapping_add(4).wrapping_add(sext16(w) << 2)
}

/// Where the `J` or `JAL` `w` at `pc` goes.
pub const fn jump_target(pc: u32, w: u32) -> u32 {
    (pc.wrapping_add(4) & 0xF000_0000) | ((w & 0x03FF_FFFF) << 2)
}

/// General-purpose register `n` (0 to 31). `r0` reads as 0 and is never written.
pub const fn gpr(n: u32) -> Reg {
    Reg(n as u16)
}

pub const RA: Reg = gpr(31);
pub const SP: Reg = gpr(29);

/// Register names, for assembly text.
pub const NAMES: [&str; 32] = [
    "zero", "at", "v0", "v1", "a0", "a1", "a2", "a3", "t0", "t1", "t2", "t3", "t4", "t5", "t6",
    "t7", "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "t8", "t9", "k0", "k1", "gp", "sp", "fp",
    "ra",
];

pub const fn sext16(x: u32) -> u32 {
    x as u16 as i16 as i32 as u32
}

/// Sign-extend the low `bits` of the 32-bit `v`.
pub fn sext(b: &mut Builder, v: Temp, bits: u32) -> Temp {
    let up = b.shl_k(v, 32 - bits);
    b.bin_k(BinOp::Sar, up, 32 - bits)
}

/// Register `r` of a 32-bit chip.
pub fn get(b: &mut Builder, r: u32) -> Temp {
    if r == 0 { b.konst(0) } else { b.get(gpr(r)) }
}

pub fn set(b: &mut Builder, r: u32, v: Temp) {
    if r != 0 {
        b.set(gpr(r), v);
    }
}

/// The address `imm(rs)` on a 32-bit chip.
pub fn address(b: &mut Builder, rs: u32, imm: u32) -> Temp {
    let base = get(b, rs);
    b.add_k(base, sext16(imm))
}

/// Emit the ops of an integer instruction that both 32-bit chips have:
/// jumps, branches, arithmetic, loads and stores, all of one cycle. `None`,
/// and no ops, if `w` isn't one.
pub fn ops(b: &mut Builder, chip: Chip, pc: u32, w: u32) -> Option<Flow> {
    let Fields {
        op,
        rs,
        rt,
        rd,
        sa,
        imm,
    } = Fields::of(w);
    let after = chip.code(pc.wrapping_add(8));
    let branch_to = chip.code(branch_target(pc, w));
    // Two registers in, one out.
    let alu = |b: &mut Builder, op: BinOp| {
        let x = get(b, rs);
        let y = get(b, rt);
        let v = b.bin(op, x, y);
        set(b, rd, v);
    };
    // A register and the immediate in, `rt` out.
    let alu_i = |b: &mut Builder, op: BinOp, k: u32| {
        let x = get(b, rs);
        let v = b.bin_k(op, x, k);
        set(b, rt, v);
    };
    match op {
        0x00 => match w & 63 {
            0x00 | 0x02 | 0x03 => {
                let op = [BinOp::Shl, BinOp::Shl, BinOp::Shr, BinOp::Sar][(w & 3) as usize];
                let x = get(b, rt);
                let v = b.bin_k(op, x, sa);
                set(b, rd, v);
            }
            0x04 | 0x06 | 0x07 => {
                let op = [BinOp::Shl, BinOp::Shl, BinOp::Shr, BinOp::Sar][(w & 3) as usize];
                let x = get(b, rt);
                let n = get(b, rs);
                let n = b.and_k(n, 31);
                let v = b.bin(op, x, n);
                set(b, rd, v);
            }
            0x08 | 0x09 => {
                let target = get(b, rs);
                let target = match chip {
                    Chip::Rsp => b.and_k(target, chip.code(!0)),
                    _ => target,
                };
                let link = w & 63 == 0x09;
                if link {
                    let r = b.konst(after);
                    set(b, rd, r);
                }
                let kind = register_jump_kind(link, rs, after);
                return Some(Flow::Delayed(exit(None, target, kind)));
            }
            0x20 | 0x21 => alu(b, BinOp::Add),
            0x22 | 0x23 => alu(b, BinOp::Sub),
            0x24 => alu(b, BinOp::And),
            0x25 => alu(b, BinOp::Or),
            0x26 => alu(b, BinOp::Xor),
            0x27 => {
                let x = get(b, rs);
                let y = get(b, rt);
                let v = b.or(x, y);
                let v = b.bin_k(BinOp::Xor, v, u32::MAX);
                set(b, rd, v);
            }
            0x2A => alu(b, BinOp::LtS),
            0x2B => alu(b, BinOp::LtU),
            _ => return None,
        },
        0x01 => {
            // BLTZ, BGEZ, BLTZAL, BGEZAL, decoded as the chip does.
            let x = get(b, rs);
            let neg = b.shr_k(x, 31);
            let cond = if rt & 1 != 0 { b.not1(neg) } else { neg };
            let link = chip.links(rt);
            if link {
                // The link is written whether or not the branch is taken.
                b.set_const(RA, after);
            }
            let target = b.konst(branch_to);
            let kind = jump_kind(link, after);
            return Some(Flow::Delayed(exit(Some(cond), target, kind)));
        }
        0x02 | 0x03 => {
            let link = op == 0x03;
            if link {
                b.set_const(RA, after);
            }
            let target = b.konst(chip.code(jump_target(pc, w)));
            return Some(Flow::Delayed(exit(None, target, jump_kind(link, after))));
        }
        0x04..=0x07 => {
            // `beq x, x` is an unconditional branch (`b`).
            let always = op == 0x04 && rs == rt;
            let x = get(b, rs);
            let cond = match op {
                0x04 if always && chip == Chip::Rsp => x,
                0x04 | 0x05 => {
                    let y = get(b, rt);
                    let eq = b.bin(BinOp::Eq, x, y);
                    if op == 0x04 { eq } else { b.not1(eq) }
                }
                // BLEZ, BGTZ: signed comparisons with 0.
                _ => {
                    let zero = b.konst(0);
                    let gt = b.bin(BinOp::LtS, zero, x);
                    if op == 0x07 { gt } else { b.not1(gt) }
                }
            };
            let target = b.konst(branch_to);
            let cond = (!always).then_some(cond);
            return Some(Flow::Delayed(exit(cond, target, JumpKind::Jump)));
        }
        0x08 | 0x09 => alu_i(b, BinOp::Add, sext16(imm)),
        0x0A => alu_i(b, BinOp::LtS, sext16(imm)),
        0x0B => alu_i(b, BinOp::LtU, sext16(imm)),
        0x0C => alu_i(b, BinOp::And, imm),
        0x0D => alu_i(b, BinOp::Or, imm),
        0x0E => alu_i(b, BinOp::Xor, imm),
        0x0F => {
            let v = b.konst(imm << 16);
            set(b, rt, v);
        }
        // The R3000 has no LWU.
        0x27 if chip == Chip::R3000 => return None,
        0x20 | 0x21 | 0x23 | 0x24 | 0x25 | 0x27 => {
            let a = address(b, rs, imm);
            let v = b.load_sized(a, size(op));
            let v = match op {
                0x20 => sext(b, v, 8),
                0x21 => sext(b, v, 16),
                _ => v,
            };
            set(b, rt, v);
        }
        0x28 | 0x29 | 0x2B => {
            let a = address(b, rs, imm);
            let v = get(b, rt);
            b.store_sized(a, v, size(op));
        }
        _ => return None,
    }
    Some(NEXT)
}

/// What the load or store `op` moves.
const fn size(op: u32) -> Size {
    match op & 3 {
        0 => Size::Byte,
        1 => Size::Half,
        _ => Size::Word,
    }
}
