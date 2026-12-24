//! Blocks: instructions that run one after another, merged into one.
//!
//! An interrupt can come between any two instructions, so compiled code has
//! to be able to stop after each. Compiled one at a time, each instruction
//! costs a look at the clock and has to leave the flags as they should be
//! then, though hardly any are ever read. But only the bus moves the clock,
//! and most instructions use it only for their own fetch, which nothing in
//! the registers changes. So the fetches of a run of such instructions, and
//! of the one after it, are made at once ([`RUN`]), and then what the
//! instructions do. When the clock reaches the budget among the fetches,
//! the call says so before anything else was done, and the dispatcher runs
//! the instructions that had their turn ([`hoist_gba::rec`]).
//!
//! A block can be entered only at its start: it is cut wherever something
//! is known to jump. The rest, such as going on after an interrupt, is the
//! interpreter's up to the next block.

use hoist_ir::{BinOp, Exit, Inst, Op, Reg, Size, Temp};
use hoist_isa_arm7tdmi as isa;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Fetch `args: [address of the first fetch, number of instructions]` at the
/// start of a block, stopping where the budget runs out.
pub const RUN: u16 = 0x100;
/// The same later in a block, where the budget may have run out already.
pub const RUN_ON: u16 = 0x101;
/// The value `args: [value, n]` rotated right by `n` (mod 32).
pub const ROTATE: u16 = 0x102;
/// Load from `args: [address]` as `ldrb`, `ldrh` and `ldr` do: turned when
/// the address is odd, and with the cycle after it that writes the register.
pub const LOAD_BYTE: u16 = 0x103;
pub const LOAD_HALF: u16 = 0x104;
pub const LOAD_WORD: u16 = 0x105;

/// Instructions in a block, at most: how far the interpreter may have to go.
const LONGEST: usize = 48;

/// Whether the ops write `r`.
pub fn sets(ops: &[Op], r: Reg) -> bool {
    ops.iter().any(|op| match op {
        Op::Set { reg, .. } => *reg == r,
        Op::If { ops, .. } => sets(ops, r),
        _ => false,
    })
}

fn width(r: Reg) -> u8 {
    isa::REGISTERS[r.0 as usize].bits
}

/// The constant `t` is, in the ops of one instruction.
fn constant(ops: &[Op], t: Temp) -> Option<u32> {
    ops.iter().find_map(|op| match op {
        Op::Const { dst, value } if *dst == t => Some(*value),
        _ => None,
    })
}

/// Where `inst` jumps, when it always jumps to the same place.
pub fn target(inst: &Inst) -> Option<u32> {
    match inst.exit {
        Exit::Jump { target, .. } | Exit::Branch { target, .. } => constant(&inst.ops, target),
        _ => None,
    }
}

/// The address `inst` starts by fetching from. (All of them do.)
fn fetched(inst: &Inst) -> Option<u32> {
    match &inst.ops[..] {
        [Op::Const { dst, value }, Op::Call { func, args, .. }, ..]
            if *func == isa::FETCH && args[..] == [*dst] =>
        {
            Some(*value)
        }
        _ => None,
    }
}

/// How many ops an instruction's own fetch is.
const FETCH_OPS: usize = 2;

/// Whether the ops leave the bus alone.
fn quiet(ops: &[Op]) -> bool {
    ops.iter().all(|op| match op {
        Op::Load { .. } | Op::Store { .. } | Op::Call { .. } => false,
        Op::If { ops, .. } => quiet(ops),
        _ => true,
    })
}

/// Merge `insts`, in the order of their addresses, into blocks that start at
/// all `entries`.
pub fn merge(insts: &[Inst], entries: &BTreeSet<u32>) -> Vec<Inst> {
    let mut out = Vec::new();
    let mut rest = insts;
    while !rest.is_empty() {
        let n = 1 + rest
            .windows(2)
            .take(LONGEST - 1)
            .take_while(|w| {
                w[0].exit == Exit::Next
                    && !sets(&w[0].ops, isa::I)
                    && w[1].addr == w[0].next_addr()
                    && !entries.contains(&w[1].addr)
                    && w.iter().all(|i| fetched(i).is_some())
            })
            .count();
        let (block, after) = rest.split_at(n);
        out.push(match block {
            [one] => one.clone(),
            _ => Block::default().merge(block),
        });
        rest = after;
    }
    out
}

#[derive(Default)]
struct Block {
    ops: Vec<Op>,
    temps: u16,
    /// The temporary that has a register's value.
    held: HashMap<Reg, Temp>,
    consts: HashMap<Temp, u32>,
    /// Temporaries that are 0 or 1.
    bits: HashSet<Temp>,
    /// Temporaries that are `op` of two others.
    bins: HashMap<Temp, (BinOp, Temp, Temp)>,
    loaded: Option<Loaded>,
}

/// The instruction's load, by its place in the ops.
struct Loaded {
    at: usize,
    addr: Temp,
    value: Temp,
    size: Size,
    /// Where the value was rotated for its address, and what that gave.
    turned: Option<(usize, Temp)>,
}

impl Block {
    fn merge(mut self, insts: &[Inst]) -> Inst {
        let mut names = Vec::new();
        let mut first = true;
        let mut rest = insts;
        while !rest.is_empty() {
            // Those that only use registers, and the one after.
            let quiet = rest
                .iter()
                .take_while(|i| quiet(&i.ops[FETCH_OPS..]))
                .count();
            let (now, after) = rest.split_at(rest.len().min(quiet + 1));
            self.fetch(now, first);
            for i in now {
                names = self.add(i);
            }
            first = false;
            rest = after;
        }
        let last = insts.last().expect("a block has instructions");
        let name = |t: Temp| names[t.0 as usize];
        let exit = match last.exit.clone() {
            Exit::Jump { target, kind } => Exit::Jump {
                target: name(target),
                kind,
            },
            Exit::Branch {
                cond,
                target,
                kind,
                taken_cycles,
            } => Exit::Branch {
                cond: name(cond),
                target: name(target),
                kind,
                taken_cycles,
            },
            other => other,
        };
        let mut used = HashSet::new();
        match exit {
            Exit::Jump { target, .. } => used.extend([target]),
            Exit::Branch { cond, target, .. } => used.extend([cond, target]),
            _ => {}
        }
        let asm: Vec<&str> = insts.iter().map(|i| i.asm.as_str()).collect();
        Inst {
            addr: insts[0].addr,
            len: insts.iter().map(|i| i.len).sum(),
            cycles: insts.iter().map(|i| i.cycles).sum(),
            asm: asm.join("; "),
            ops: needed(self.ops, &mut HashSet::new(), &mut used, true),
            exit,
            temps: self.temps,
        }
    }

    fn temp(&mut self) -> Temp {
        self.temps += 1;
        Temp(self.temps - 1)
    }

    fn constant(&mut self, value: u32) -> Temp {
        let dst = self.temp();
        self.ops.push(Op::Const { dst, value });
        self.is_constant(dst, value);
        dst
    }

    fn is_constant(&mut self, t: Temp, value: u32) {
        self.consts.insert(t, value);
        if value < 2 {
            self.bits.insert(t);
        }
    }

    /// The fetches of `insts`.
    fn fetch(&mut self, insts: &[Inst], first: bool) {
        let at = fetched(&insts[0]).expect("a block's instructions fetch");
        let at = self.constant(at);
        let (func, args) = if first && insts.len() == 1 {
            (isa::FETCH, vec![at])
        } else {
            let n = self.constant(insts.len() as u32);
            (if first { RUN } else { RUN_ON }, vec![at, n])
        };
        let dst = self.temp();
        self.ops.push(Op::Call { dst, func, args });
    }

    /// Everything but the fetch of one instruction. Returns what its
    /// temporaries are called in the block.
    fn add(&mut self, inst: &Inst) -> Vec<Temp> {
        let mut names: Vec<Temp> = (0..inst.temps).map(|t| Temp(self.temps + t)).collect();
        self.temps += inst.temps;
        // Temporaries set in an `If`, or twice, are no use after the fact.
        let mut defs = vec![0; names.len()];
        count(&inst.ops, 1, &mut defs);
        let single = |t: Temp| defs[t.0 as usize] == 1;
        self.loaded = None;
        for op in &inst.ops[FETCH_OPS..] {
            if let Op::Get { dst, reg } = op
                && single(*dst)
            {
                if let Some(&t) = self.held.get(reg) {
                    names[dst.0 as usize] = t;
                    continue;
                }
                self.held.insert(*reg, names[dst.0 as usize]);
                if width(*reg) == 1 {
                    self.bits.insert(names[dst.0 as usize]);
                }
            }
            let new = renamed(op, &names);
            if !quiet(std::slice::from_ref(op))
                && !matches!(op, Op::Call { func, .. } if *func == isa::IDLE)
            {
                self.loaded = None;
            }
            match (op, &new) {
                (Op::Set { src: old, .. }, Op::Set { reg, src }) => {
                    // The register keeps all of it.
                    let whole = match width(*reg) {
                        1 => self.bits.contains(src),
                        w => w == 32,
                    };
                    if whole && single(*old) {
                        self.held.insert(*reg, *src);
                    } else {
                        self.held.remove(reg);
                    }
                }
                (_, Op::Load { dst, addr, size }) => {
                    self.loaded = Some(Loaded {
                        at: self.ops.len(),
                        addr: *addr,
                        value: *dst,
                        size: *size,
                        turned: None,
                    });
                }
                (_, Op::Call { func, args, .. })
                    if *func == isa::IDLE && self.is(args[0], 1) && self.load() =>
                {
                    continue;
                }
                (_, Op::If { ops, .. }) => self.held.retain(|&r, _| !sets(ops, r)),
                (Op::Const { dst: old, .. }, Op::Const { dst, value }) if single(*old) => {
                    self.is_constant(*dst, *value);
                }
                (
                    Op::Bin {
                        dst: old,
                        a: x,
                        b: y,
                        ..
                    },
                    Op::Bin { dst, op, a, b },
                ) if [old, x, y].iter().all(|t| single(**t)) => {
                    match self.simpler(*op, *a, *b) {
                        Some(Simpler::Is(t)) => {
                            names[old.0 as usize] = t;
                            continue;
                        }
                        Some(Simpler::Const(value)) => {
                            names[old.0 as usize] = self.constant(value);
                            continue;
                        }
                        Some(Simpler::Rotated(v, n)) => {
                            self.turned(*dst, v, n);
                            self.ops.push(Op::Call {
                                dst: *dst,
                                func: ROTATE,
                                args: vec![v, n],
                            });
                            continue;
                        }
                        None => {}
                    }
                    if self.is_bit(*op, *a, *b) {
                        self.bits.insert(*dst);
                    }
                    self.bins.insert(*dst, (*op, *a, *b));
                }
                _ => {}
            }
            self.ops.push(new);
        }
        names
    }

    fn is(&self, t: Temp, value: u32) -> bool {
        self.consts.get(&t) == Some(&value)
    }

    /// Whether `op` of these is 0 or 1.
    fn is_bit(&self, op: BinOp, a: Temp, b: Temp) -> bool {
        match op {
            BinOp::Eq | BinOp::LtU | BinOp::GtU | BinOp::LtS => true,
            BinOp::Shr => self.is(b, 31),
            BinOp::And => self.bits.contains(&a) || self.bits.contains(&b),
            BinOp::Or | BinOp::Xor => self.bits.contains(&a) && self.bits.contains(&b),
            _ => false,
        }
    }

    /// `dst` is `v` rotated right by `n`. Note it when that is what the CPU
    /// does with what it loads.
    fn turned(&mut self, dst: Temp, v: Temp, n: Temp) {
        let at = self.ops.len();
        let Some(l) = self.loaded.as_mut().filter(|l| l.value == v) else {
            return;
        };
        let of = |t: Temp, op: BinOp, k: u32| match self.bins.get(&t) {
            Some(&(o, x, y)) if o == op && self.consts.get(&y) == Some(&k) => Some(x),
            _ => None,
        };
        let mask = l.size.bytes() - 1;
        if of(n, BinOp::Shl, 3).and_then(|x| of(x, BinOp::And, mask)) == Some(l.addr) {
            l.turned = Some((at, dst));
        }
    }

    /// Make the load, the rotation and the cycle after them one call, if they
    /// are what `ldrb`, `ldrh` and `ldr` do. The value is there from the load
    /// on, which nothing can tell.
    fn load(&mut self) -> bool {
        let Some(l) = self.loaded.take() else {
            return false;
        };
        let even = self.consts.get(&l.addr).is_some_and(|a| a & 3 == 0);
        let dst = match l.turned {
            Some((i, dst)) => {
                self.ops.remove(i);
                dst
            }
            None if even || l.size == Size::Byte => l.value,
            None => return false,
        };
        self.ops[l.at] = Op::Call {
            dst,
            func: match l.size {
                Size::Byte => LOAD_BYTE,
                Size::Half => LOAD_HALF,
                _ => LOAD_WORD,
            },
            args: vec![l.addr],
        };
        true
    }

    /// What `op` of these comes to, if there is a shorter way to say it.
    fn simpler(&self, op: BinOp, a: Temp, b: Temp) -> Option<Simpler> {
        let (x, y) = (self.consts.get(&a).copied(), self.consts.get(&b).copied());
        if let (Some(x), Some(y)) = (x, y) {
            return Some(Simpler::Const(op.eval(x, y)));
        }
        match (op, x, y) {
            (
                BinOp::Add
                | BinOp::Sub
                | BinOp::Or
                | BinOp::Xor
                | BinOp::Shl
                | BinOp::Shr
                | BinOp::Sar,
                _,
                Some(0),
            ) => Some(Simpler::Is(a)),
            (BinOp::Add | BinOp::Or | BinOp::Xor, Some(0), _) => Some(Simpler::Is(b)),
            (BinOp::And, Some(0), _) | (BinOp::And | BinOp::LtU, _, Some(0)) => {
                Some(Simpler::Const(0))
            }
            (BinOp::Shl | BinOp::Shr, _, Some(32..)) => Some(Simpler::Const(0)),
            (BinOp::And, _, Some(1)) if self.bits.contains(&a) => Some(Simpler::Is(a)),
            (BinOp::Xor, ..) if a == b => Some(Simpler::Const(0)),
            _ => self.rotation(op, a, b),
        }
    }

    /// A value rotated right by up to 31, when this puts it together.
    fn rotation(&self, op: BinOp, a: Temp, b: Temp) -> Option<Simpler> {
        let bin = |t: Temp| self.bins.get(&t).copied();
        let (BinOp::Or, Some((BinOp::Shr, v, n)), Some((BinOp::Shl, w, m))) = (op, bin(a), bin(b))
        else {
            return None;
        };
        let Some((BinOp::Sub, k, by)) = bin(m) else {
            return None;
        };
        let Some((BinOp::And, x, mask)) = bin(n) else {
            return None;
        };
        (v == w && by == n && self.is(k, 32) && self.is(mask, 31)).then_some(Simpler::Rotated(v, x))
    }
}

/// What an op comes to.
enum Simpler {
    Is(Temp),
    Const(u32),
    /// A value rotated right by another.
    Rotated(Temp, Temp),
}

/// How often each temporary is set; those in an `If` count twice.
fn count(ops: &[Op], weight: u32, defs: &mut [u32]) {
    for op in ops {
        if let Op::If { ops, .. } = op {
            count(ops, 2, defs);
        } else if let Some(t) = defined(op) {
            defs[t.0 as usize] += weight;
        }
    }
}

/// The temporary an op sets.
fn defined(op: &Op) -> Option<Temp> {
    match op {
        Op::Const { dst, .. }
        | Op::Const64 { dst, .. }
        | Op::Get { dst, .. }
        | Op::Load { dst, .. }
        | Op::Bin { dst, .. }
        | Op::Bin64 { dst, .. }
        | Op::Ext { dst, .. }
        | Op::Trunc { dst, .. }
        | Op::Select { dst, .. }
        | Op::Call { dst, .. } => Some(*dst),
        Op::Set { .. } | Op::Store { .. } | Op::If { .. } => None,
    }
}

/// Change every temporary of an op, those of an `If`'s ops too.
fn each_temp(op: &mut Op, f: &mut impl FnMut(&mut Temp)) {
    match op {
        Op::Const { dst, .. } | Op::Const64 { dst, .. } | Op::Get { dst, .. } => f(dst),
        Op::Set { src, .. } => f(src),
        Op::Load { dst, addr, .. } => {
            f(dst);
            f(addr);
        }
        Op::Store { addr, src, .. } => {
            f(addr);
            f(src);
        }
        Op::Bin { dst, a, b, .. } | Op::Bin64 { dst, a, b, .. } => {
            f(dst);
            f(a);
            f(b);
        }
        Op::Ext { dst, src, .. } | Op::Trunc { dst, src } => {
            f(dst);
            f(src);
        }
        Op::Select { dst, cond, a, b } => {
            f(dst);
            f(cond);
            f(a);
            f(b);
        }
        Op::If { cond, ops } => {
            f(cond);
            for op in ops {
                each_temp(op, f);
            }
        }
        Op::Call { dst, args, .. } => {
            f(dst);
            for a in args {
                f(a);
            }
        }
    }
}

fn renamed(op: &Op, names: &[Temp]) -> Op {
    let mut op = op.clone();
    each_temp(&mut op, &mut |t| *t = names[t.0 as usize]);
    op
}

/// The ops that matter: not what sets a register that is set again before
/// anything can read it (`over`), nor what gives a temporary that is not
/// `used`. `top` is whether they always run.
fn needed(ops: Vec<Op>, over: &mut HashSet<Reg>, used: &mut HashSet<Temp>, top: bool) -> Vec<Op> {
    let mut out = Vec::new();
    for mut op in ops.into_iter().rev() {
        match &mut op {
            Op::Set { reg, .. } => {
                if over.contains(reg) {
                    continue;
                }
                if top {
                    over.insert(*reg);
                }
            }
            Op::If { ops, .. } => {
                *ops = needed(std::mem::take(ops), over, used, false);
                if ops.is_empty() {
                    continue;
                }
            }
            Op::Load { .. } | Op::Store { .. } => {}
            // What was done so far has to be right if it stops here.
            Op::Call { func, .. } if matches!(*func, RUN | RUN_ON) => over.clear(),
            Op::Call { func, .. } if *func != ROTATE => {}
            op => {
                if defined(op).is_some_and(|t| !used.contains(&t)) {
                    continue;
                }
                if let Op::Get { reg, .. } = op {
                    over.remove(reg);
                }
            }
        }
        let dst = defined(&op);
        if let Op::If { cond, .. } = op {
            // The rest are in already.
            used.insert(cond);
        } else {
            each_temp(&mut op, &mut |t| {
                if Some(*t) != dst {
                    used.insert(*t);
                }
            });
        }
        out.push(op);
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_interp::{Bus, Registers, Scratch, execute};
    use hoist_ir::Isa;
    use hoist_isa_arm7tdmi::{Arm7, THUMB, mode};

    /// Notes every use of the bus, one instruction's as the CPU makes it.
    #[derive(Default)]
    struct Log(Vec<(u16, u32, u32)>);

    const LOAD: u16 = 0x200;
    const STORE: u16 = 0x210;

    impl Bus for Log {
        fn read8(&mut self, addr: u32) -> u8 {
            self.read(addr, Size::Byte) as u8
        }
        fn write8(&mut self, addr: u32, value: u8) {
            self.write(addr, Size::Byte, value as u32);
        }
        fn read(&mut self, addr: u32, size: Size) -> u32 {
            let bytes = size.bytes();
            self.0.push((LOAD + bytes as u16, addr, 0));
            let v = (addr ^ self.0.len() as u32).wrapping_mul(0x9E37_79B1);
            v >> (32 - bytes * 8)
        }
        fn write(&mut self, addr: u32, size: Size, value: u32) {
            let bytes = size.bytes();
            let value = value << (32 - bytes * 8);
            self.0.push((STORE + bytes as u16, addr, value));
        }
        fn call(&mut self, func: u16, args: &[u32]) -> u32 {
            let mut load = |size, mask| {
                let v = self.read(args[0], size);
                self.0.push((isa::IDLE, 1, 0));
                v.rotate_right((args[0] & mask) * 8)
            };
            match func {
                RUN | RUN_ON => {
                    let width = if args[0] & THUMB != 0 { 2 } else { 4 };
                    for i in 0..args[1] {
                        self.0.push((isa::FETCH, args[0] + i * width, 0));
                    }
                    0
                }
                ROTATE => args[0].rotate_right(args[1]),
                LOAD_BYTE => load(Size::Byte, 0),
                LOAD_HALF => load(Size::Half, 1),
                LOAD_WORD => load(Size::Word, 3),
                _ => {
                    self.0
                        .push((func, args[0], args.get(1).copied().unwrap_or(0)));
                    args[0] ^ 0x1234_5678
                }
            }
        }
    }

    /// Run `insts` until one jumps. Returns the registers, the bus's log and
    /// where it goes.
    fn run(insts: &[Inst], start: &[u32]) -> (Vec<u32>, Log, u32) {
        let mut regs = Registers::new(isa::REGISTERS);
        for (i, &v) in start.iter().enumerate() {
            regs.set(Reg(i as u16), v);
        }
        let (mut log, mut scratch) = (Log::default(), Scratch::default());
        let mut pc = insts[0].addr;
        for i in insts {
            if i.addr != pc {
                break;
            }
            pc = execute(i, &mut regs, &mut log, &mut scratch).next_pc;
        }
        (regs.values().to_vec(), log, pc)
    }

    /// Blocks do what their instructions do, and use the bus as they do.
    #[test]
    fn blocks_agree_with_their_instructions() {
        let mut state = 1u32;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let mut merged = 0;
        for round in 0..60_000 {
            let thumb = round % 3 != 0;
            // Mostly without a condition.
            let code: Vec<u8> = (0..24)
                .flat_map(|_| {
                    let w = random();
                    let always = !thumb && w & 7 != 0;
                    let w = random() | if always { 0xE000_0000 } else { 0 };
                    let w = if always { w & 0xEFFF_FFFF } else { w };
                    w.to_le_bytes()
                })
                .collect();
            let base = 0x0800_0000;
            let mut fetch = |a: u32| code[(a - base) as usize % code.len()];
            let mut insts = Vec::new();
            let mut at = base + 8 + thumb as u32;
            for _ in 0..12 {
                if isa::is_undefined(at, &mut fetch) {
                    break;
                }
                let i = Arm7.lift(at, &mut fetch);
                at = i.next_addr();
                insts.push(i);
            }
            if insts.is_empty() {
                continue;
            }
            let mut regs: Vec<u32> = (0..isa::COUNT)
                .map(|_| match random() % 4 {
                    0 => random() % 40,
                    1 => u32::MAX - random() % 3,
                    2 => 0x8000_0000,
                    _ => random(),
                })
                .collect();
            regs[isa::MODE.0 as usize] = mode::SYSTEM;
            let blocks = merge(&insts, &BTreeSet::new());
            merged += insts.len() - blocks.len();
            let (a, b) = (run(&insts, &regs), run(&blocks, &regs));
            let asm: Vec<&str> = insts.iter().map(|i| i.asm.as_str()).collect();
            assert_eq!((&a.0, a.2), (&b.0, b.2), "round {round}: {asm:?}");
            assert_eq!(a.1.0, b.1.0, "round {round}: {asm:?}");
        }
        assert!(merged > 100_000, "only {merged} merged");
    }

    /// Nothing sets a flag that is set again, unless the block can stop there.
    #[test]
    fn leaves_out_flags_nothing_can_see() {
        // adds r0, #1; adds r0, #2; ldr r1, [r0]; adds r0, #3
        let code = [0x3001u16, 0x3002, 0x6801, 0x3003];
        let mut fetch = |a: u32| {
            let h = code.get(a as usize / 2).copied().unwrap_or(0);
            h.to_le_bytes()[a as usize & 1]
        };
        let insts: Vec<Inst> = (0..4).map(|i| Arm7.lift(i * 2 + 1, &mut fetch)).collect();
        let blocks = merge(&insts, &BTreeSet::new());
        assert_eq!(blocks.len(), 1);
        let count = |r: Reg| {
            let set = |op: &&Op| matches!(op, Op::Set { reg, .. } if *reg == r);
            blocks[0].ops.iter().filter(set).count()
        };
        // Once before the last instruction, and once after.
        assert_eq!(
            (count(isa::N), count(isa::V), count(isa::gpr(0))),
            (2, 2, 2)
        );
        // One that is jumped to starts another block.
        assert_eq!(merge(&insts, &BTreeSet::from([3])).len(), 2);
    }
}
