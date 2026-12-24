//! Every instruction against the SingleStepTests for the ARM7TDMI
//! (<https://github.com/SingleStepTests/ARM7TDMI>): random registers and
//! operands, with the registers after it and every bus cycle it made.
//! `scripts/fetch-test-roms.sh gba` fetches a sample of each kind.

use hoist_interp::{Bus, Registers, Scratch, execute};
use hoist_ir::{Isa, Reg, Size};
use hoist_isa_arm7tdmi::*;
use std::path::Path;

/// A bus cycle: what it does, its size, address and data, and whether it
/// follows on from the last.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Cycle {
    kind: Kind,
    size: u32,
    addr: u32,
    data: Option<u32>,
    follows: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Code,
    Read,
    Write,
}

/// A CPU's state, as the tests list it: r0 to r15, FIQ's r8 to r14, then r13
/// and r14 of supervisor, abort, IRQ and undefined mode, CPSR, SPSR of FIQ,
/// supervisor, abort, IRQ and undefined mode, the two instructions in the
/// pipeline, and how the next fetch goes.
type State = [u32; 40];

struct Test {
    before: State,
    after: State,
    cycles: Vec<Cycle>,
    opcode: u32,
    addr: u32,
}

/// The tests in a file, which may be cut short.
fn read(bytes: &[u8]) -> Vec<Test> {
    let word = |at: usize| {
        Some(u32::from_le_bytes(
            bytes.get(at..at + 4)?.try_into().unwrap(),
        ))
    };
    let words = |at: usize| -> Option<State> {
        let mut s = [0; 40];
        for (i, x) in s.iter_mut().enumerate() {
            *x = word(at + i * 4)?;
        }
        Some(s)
    };
    let mut tests = Vec::new();
    let mut at = 8;
    // Each part starts with its size.
    while let Some(size) = word(at).filter(|&n| at + n as usize <= bytes.len()) {
        let mut parts = [0; 4];
        let mut p = at + 4;
        for part in &mut parts {
            *part = p;
            p += word(p).unwrap() as usize;
        }
        let [before, after, cycles, opcode] = parts;
        let cycles = (0..word(cycles + 8).unwrap() as usize).map(|i| {
            let f = |n: usize| word(cycles + 12 + i * 24 + n * 4).unwrap();
            let kind = [Kind::Code, Kind::Read, Kind::Write][f(0) as usize];
            Cycle {
                kind,
                size: f(1),
                addr: f(2),
                data: (kind != Kind::Code).then_some(f(3)),
                follows: f(5) & 1 != 0,
            }
        });
        tests.push(Test {
            before: words(before + 8).unwrap(),
            after: words(after + 8).unwrap(),
            cycles: cycles.collect(),
            opcode: word(opcode + 8).unwrap(),
            addr: word(opcode + 12).unwrap(),
        });
        at += size as usize;
    }
    tests
}

/// The bus, giving the data the test says and noting what is done.
struct Tested<'a> {
    test: &'a Test,
    cycles: Vec<Cycle>,
    follows: bool,
}

impl Tested<'_> {
    fn data(&mut self, kind: Kind, size: Size, addr: u32, v: u32, follows: bool) -> u32 {
        let same = |c: &&Cycle| c.kind == Kind::Read && c.addr == addr;
        let read = self.test.cycles.iter().find(same).and_then(|c| c.data);
        let v = if kind == Kind::Read {
            read.unwrap_or(0)
        } else {
            v
        };
        self.cycles.push(Cycle {
            kind,
            size: size.bytes(),
            addr,
            data: Some(v),
            follows,
        });
        self.follows = false;
        v
    }

    fn fetch(&mut self, addr: u32) {
        self.cycles.push(Cycle {
            kind: Kind::Code,
            size: if addr & THUMB != 0 { 2 } else { 4 },
            addr: addr & !THUMB,
            data: None,
            follows: self.follows,
        });
        self.follows = true;
    }
}

impl Bus for Tested<'_> {
    fn read8(&mut self, a: u32) -> u8 {
        self.data(Kind::Read, Size::Byte, a, 0, false) as u8
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.data(Kind::Write, Size::Byte, a, v as u32, false);
    }
    fn read(&mut self, a: u32, size: Size) -> u32 {
        self.data(Kind::Read, size, a, 0, false)
    }
    fn write(&mut self, a: u32, size: Size, v: u32) {
        let v = if size == Size::Half { v & 0xFFFF } else { v };
        self.data(Kind::Write, size, a, v, false);
    }
    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        match func {
            FETCH => self.fetch(args[0]),
            REFILL => {
                self.follows = false;
                self.fetch(args[0]);
                let next = if args[0] & THUMB != 0 { 2 } else { 4 };
                self.fetch(args[0].wrapping_add(next));
            }
            IDLE => self.follows = false,
            LOAD_NEXT => return self.data(Kind::Read, Size::Word, args[0], 0, true),
            _ => {
                self.data(Kind::Write, Size::Word, args[0], args[1], true);
            }
        }
        0
    }
}

const FLAGS: [(Reg, u32); 6] = [(N, 31), (Z, 30), (C, 29), (V, 28), (I, 7), (F, 6)];

/// Where a state lists each bank's r13, and its SPSR.
const PLACES: [(usize, usize); 6] = [(13, 0), (21, 32), (27, 35), (23, 33), (25, 34), (29, 36)];

fn load(s: &State) -> Registers {
    let mut r = Registers::new(REGISTERS);
    let m = s[31] & 0x1F;
    let fiq = m == mode::FIQ;
    for n in 0..8 {
        r.set(gpr(n), s[n as usize]);
    }
    for n in 0..5 {
        let (user, own) = (s[8 + n], s[16 + n]);
        let (here, there) = if fiq { (own, user) } else { (user, own) };
        r.set(gpr(8 + n as u32), here);
        r.set(Reg(OTHER_R8.0 + n as u16), there);
    }
    for (b, (sp, spsr)) in BANKS.iter().zip(PLACES) {
        r.set(b.sp, s[sp]);
        r.set(b.lr, s[sp + 1]);
        r.set(b.spsr, if spsr == 0 { 0 } else { s[spsr] });
    }
    let b = bank_of(m);
    r.set(SP, r.get(b.sp));
    r.set(LR, r.get(b.lr));
    r.set(SPSR, r.get(b.spsr));
    for (f, at) in FLAGS {
        r.set(f, s[31] >> at);
    }
    r.set(MODE, m);
    r
}

fn save(r: &Registers, pc: u32) -> State {
    let mut s = [0; 40];
    let m = r.get(MODE);
    let fiq = m == mode::FIQ;
    for n in 0..8 {
        s[n as usize] = r.get(gpr(n));
    }
    for n in 0..5 {
        let (here, there) = (r.get(gpr(8 + n as u32)), r.get(Reg(OTHER_R8.0 + n as u16)));
        (s[8 + n], s[16 + n]) = if fiq { (there, here) } else { (here, there) };
    }
    for (b, (sp, spsr)) in BANKS.iter().zip(PLACES) {
        let here = std::ptr::eq(b, bank_of(m)) || b.mode == bank_of(m).mode;
        let of = |own, current| r.get(if here { current } else { own });
        s[sp] = of(b.sp, SP);
        s[sp + 1] = of(b.lr, LR);
        if spsr != 0 {
            s[spsr] = of(b.spsr, SPSR);
        }
    }
    s[15] = (pc & !THUMB).wrapping_add(if pc & THUMB != 0 { 4 } else { 8 });
    s[31] = FLAGS.iter().fold(m, |v, &(f, at)| v | r.get(f) << at) | (pc & THUMB) << 5;
    s
}

/// Whether an instruction uses the program counter in a way the manual calls
/// unpredictable, so that what the tests expect is only one emulator's answer.
fn unpredictable(name: &str, w: u32) -> bool {
    let [rn, rd, rs, rm] = [16, 12, 8, 0].map(|at| w >> at & 15 == 15);
    let writes_base = w >> 21 & 1 != 0 || w >> 24 & 1 == 0;
    match name {
        "arm_mrs" => rd,
        "arm_mul_mla" => rn || rs || rm,
        "arm_swp" => rn,
        "arm_mull_mlal" => rn || rd || rs || rm,
        // Writing the base back, from the program counter or while moving
        // user mode's registers (which a load of the program counter isn't).
        "arm_ldm_stm" => {
            let user = w >> 22 & 1 != 0 && (w >> 20 & 1 == 0 || w >> 15 & 1 == 0);
            w >> 21 & 1 != 0 && (rn || user)
        }
        n if n.starts_with("arm_ldr") => rn && writes_base,
        _ => false,
    }
}

/// Run a test: what was wrong, if anything.
fn run(name: &str, t: &Test) -> Result<(), String> {
    let thumb = t.before[31] >> 5 & 1;
    let mut regs = load(&t.before);
    let bytes = t.opcode.to_le_bytes();
    // Nothing before or after it, so BL's halves come alone.
    let len = if thumb != 0 { 2 } else { 4 };
    let inst = Arm7.lift(t.addr | thumb, &mut |a| {
        let i = a.wrapping_sub(t.addr);
        if i < len { bytes[i as usize] } else { 0 }
    });
    let mut bus = Tested {
        test: t,
        cycles: Vec::new(),
        follows: t.before[39] & 1 != 0,
    };
    let out = execute(&inst, &mut regs, &mut bus, &mut Scratch::default());
    let mut got = save(&regs, out.next_pc);
    let mut want = t.after;
    // The pipeline's contents, and what the next fetch is.
    got[37..39].copy_from_slice(&want[37..39]);
    got[39] = want[39] & !1 | bus.follows as u32;
    if name.contains("mul") || (name == "thumb_data_proc" && t.opcode >> 6 & 15 == 13) {
        // The multiplier's carry.
        want[31] = want[31] & !(1 << 29) | got[31] & 1 << 29;
    }
    // The status registers' unused bits, which the tests keep.
    for i in [31, 32, 33, 34, 35, 36] {
        got[i] &= 0xF000_00FF;
        want[i] &= 0xF000_00FF;
    }
    if name.starts_with("arm_msr") {
        // The Thumb bit, which it shouldn't change.
        want[31] &= !(1 << 5);
    }
    // Nor do we keep the low bits of a program counter that isn't aligned.
    let mask = if want[31] >> 5 & 1 != 0 { !1 } else { !3 };
    want[15] &= mask;
    let mut cycles = t.cycles.clone();
    for c in cycles.iter_mut().skip(1).filter(|c| c.kind == Kind::Code) {
        c.addr &= mask;
    }
    if got != want {
        let wrong: Vec<String> = (0..40)
            .filter(|&i| got[i] != want[i])
            .map(|i| format!("[{i}] {:08x}, not {:08x}", got[i], want[i]))
            .collect();
        return Err(format!("{}: {}", inst.asm, wrong.join(", ")));
    }
    if bus.cycles != cycles {
        return Err(format!("{}: {:x?}, not {cycles:x?}", inst.asm, bus.cycles));
    }
    Ok(())
}

#[test]
fn single_step_tests() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../test-roms/gba/arm7tdmi");
    let Ok(files) = std::fs::read_dir(&dir) else {
        eprintln!("skipped: no {}", dir.display());
        return;
    };
    let mut failed = false;
    let mut total = 0;
    for file in files {
        let path = file.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy();
        let name = name.trim_end_matches(".json.bin");
        let tests = read(&std::fs::read(&path).unwrap());
        let tests = tests.iter().filter(|t| !unpredictable(name, t.opcode));
        let tests: Vec<&Test> = tests.collect();
        assert!(!tests.is_empty(), "{name} has no tests");
        let wrong: Vec<String> = tests.iter().filter_map(|t| run(name, t).err()).collect();
        if !wrong.is_empty() {
            failed = true;
            println!("{name}: {} of {} fail", wrong.len(), tests.len());
            for w in wrong.iter().take(4) {
                println!("  {w}");
            }
        }
        total += tests.len();
    }
    println!("{total} tests");
    assert!(!failed);
}
