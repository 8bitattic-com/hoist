//! The 65816 as the Super NES clocks it (the Ricoh 5A22).
//!
//! `hoist-isa-65816` counts an instruction's internal cycles; here they
//! become master clocks. The fetches, reads and writes are charged by the
//! bus ([`crate::machine`]), by the address each one touches.

use hoist_core::Loc;
use hoist_ir::{Exit, Inst, Isa, JumpKind, Op, Temp};
use hoist_isa_65816::{Mode, W65816};

/// Master clocks an internal cycle takes.
pub const INTERNAL: u64 = 6;

/// Lift the instruction at `addr` (`K:PC`) in `mode`, with [`Inst::cycles`]
/// and a taken branch's cost in master clocks.
///
/// The program counter wraps within its bank, so an instruction that ends
/// at the bank's last byte carries on at the bank's start: it is lifted as
/// a jump there.
pub fn lift(mode: Mode, addr: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    let mut inst = W65816 { mode }.lift(addr, fetch);
    inst.cycles *= INTERNAL as u32;
    if let Exit::Branch { taken_cycles, .. } = &mut inst.exit {
        *taken_cycles *= INTERNAL as u32;
    }
    let next = inst.next_addr();
    if inst.exit == Exit::Next && next & 0xFF_0000 != addr & 0xFF_0000 {
        let target = Temp(inst.temps);
        inst.temps += 1;
        inst.ops.push(Op::Const {
            dst: target,
            value: (addr & 0xFF_0000) | (next & 0xFFFF),
        });
        inst.exit = Exit::Jump {
            target,
            kind: JumpKind::Jump,
        };
    }
    inst
}

/// Where ROM code is, in traces, misses and labels: the space is the mode
/// it runs in ([`Mode::bits`]) and the address is `K:PC`.
pub fn loc(mode: Mode, addr: u32) -> Loc {
    Loc {
        space: mode.bits(),
        addr,
    }
}
