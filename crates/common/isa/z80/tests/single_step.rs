//! Runs a sample of SingleStepTests' Z80 suite: every opcode, prefixed and
//! undocumented ones too, from random states. Registers, flags, MEMPTR, Q, R,
//! memory, ports and T-states must all match, and so must the T-state of
//! each access.
//!
//! Fetch the tests with `scripts/fetch-test-roms.sh sms` (not committed).

use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::Reg;
use hoist_isa_z80::*;
use hoist_util::json::{self, Value};
use std::path::PathBuf;

/// What an access did: `r` or `w` for memory, `i` or `o` for a port, then
/// the address and the byte.
type Access = (char, u32, u8);

struct Machine {
    ram: Vec<u8>,
    /// Bytes to give when a port is read.
    ports: Vec<u8>,
    log: Vec<Access>,
}

impl Bus for Machine {
    fn read8(&mut self, a: u32) -> u8 {
        assert!(a < 0x10000, "read at {a:x}");
        let v = self.ram[a as usize];
        self.log.push(('r', a, v));
        v
    }
    fn write8(&mut self, a: u32, v: u8) {
        assert!(a < 0x10000, "write at {a:x}");
        self.log.push(('w', a, v));
        self.ram[a as usize] = v;
    }
    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        match func {
            IN => {
                let v = self.ports.pop().expect("a port to read");
                self.log.push(('i', args[0], v));
                v as u32
            }
            OUT => {
                self.log.push(('o', args[0], args[1] as u8));
                0
            }
            _ => panic!("no function {func}"),
        }
    }
}

fn num(v: &Value, key: &str) -> u32 {
    v.get(key)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("no {key}")) as u32
}

/// The suite's names for registers held as they are here.
const PLAIN: [(&str, Reg); 18] = [
    ("a", A),
    ("b", B),
    ("c", C),
    ("d", D),
    ("e", E),
    ("h", H),
    ("l", L),
    ("sp", SP),
    ("af_", AF2),
    ("bc_", BC2),
    ("de_", DE2),
    ("hl_", HL2),
    ("i", I),
    ("im", IM),
    ("iff1", IFF1),
    ("iff2", IFF2),
    ("ei", EI_PENDING),
    ("wz", WZ),
];
const PAIRS: [(&str, Reg, Reg); 2] = [("ix", IXH, IXL), ("iy", IYH, IYL)];
const FLAGS: [Reg; 8] = [FC, FN, FP, FX, FH, FY, FZ, FS];

fn load(state: &Value) -> Registers {
    let mut regs = Registers::new(REGISTERS);
    for (name, reg) in PLAIN {
        regs.set(reg, num(state, name));
    }
    for (name, hi, lo) in PAIRS {
        let v = num(state, name);
        regs.set(hi, v >> 8);
        regs.set(lo, v & 0xFF);
    }
    let f = num(state, "f");
    for (bit, reg) in FLAGS.into_iter().enumerate() {
        regs.set(reg, f >> bit & 1);
    }
    let r = num(state, "r");
    regs.set(R, r & 0x7F);
    regs.set(R7, r >> 7);
    // The suite's Q is the flags, if the last instruction changed them.
    regs.set(Q, (num(state, "q") != 0) as u32);
    regs
}

/// Compare the registers with the state the test ends in.
fn compare(regs: &Registers, pc: u32, state: &Value, wrong: &mut Vec<String>) {
    let mut check = |name: &str, got: u32| {
        let want = num(state, name);
        if got != want {
            wrong.push(format!("{name} is {got:x}, not {want:x}"));
        }
    };
    check("pc", pc);
    for (name, reg) in PLAIN {
        check(name, regs.get(reg));
    }
    for (name, hi, lo) in PAIRS {
        check(name, regs.get(hi) << 8 | regs.get(lo));
    }
    let f = FLAGS
        .into_iter()
        .enumerate()
        .fold(0, |f, (bit, reg)| f | regs.get(reg) << bit);
    check("f", f);
    check("r", regs.get(R7) << 7 | regs.get(R));
    check("q", if regs.get(Q) != 0 { f } else { 0 });
}

/// The accesses the suite's bus shows after the instruction's own bytes, and
/// the T-state of each.
fn bus_accesses(test: &Value) -> Vec<(u32, char)> {
    let cycles = test.get("cycles").and_then(Value::as_array).unwrap();
    let pins = |c: &Value| c.as_array().unwrap()[2].as_str().unwrap().to_string();
    let kinds = cycles.iter().map(|c| match pins(c).as_str() {
        "----" => None,
        "r-m-" => Some('r'),
        "-wm-" => Some('w'),
        "r--i" => Some('i'),
        "-w-i" => Some('o'),
        p => panic!("pins {p}"),
    });
    (0..)
        .zip(kinds)
        .filter_map(|(t, k)| k.map(|k| (t, k)))
        .collect()
}

fn run(test: &Value, wrong: &mut Vec<String>) {
    let (first, last) = (test.get("initial").unwrap(), test.get("final").unwrap());
    let bytes = |state: &Value| -> Vec<(u32, u8)> {
        let ram = state.get("ram").and_then(Value::as_array).unwrap();
        ram.iter()
            .map(|b| {
                let b = b.as_array().unwrap();
                (b[0].as_u64().unwrap() as u32, b[1].as_u64().unwrap() as u8)
            })
            .collect()
    };
    let mut m = Machine {
        ram: vec![0; 0x10000],
        ports: Vec::new(),
        log: Vec::new(),
    };
    for (a, v) in bytes(first) {
        m.ram[a as usize] = v;
    }
    let mut ports = Vec::new();
    if let Some(list) = test.get("ports").and_then(Value::as_array) {
        for p in list {
            let p = p.as_array().unwrap();
            let v = p[1].as_u64().unwrap() as u8;
            let kind = if p[2].as_str() == Some("r") {
                m.ports.push(v);
                'i'
            } else {
                'o'
            };
            ports.push((kind, p[0].as_u64().unwrap() as u32, v));
        }
    }

    let mut regs = load(first);
    // The runtime's part, before each instruction.
    regs.set(EI_PENDING, 0);
    let pc = num(first, "pc");
    let timed = Z80.lift_timed(pc, &mut |a| m.ram[a as usize]);
    let out = execute(&timed.inst, &mut regs, &mut m, &mut Scratch::default());

    compare(&regs, out.next_pc & 0xFFFF, last, wrong);
    for (a, v) in bytes(last) {
        if m.ram[a as usize] != v {
            wrong.push(format!("[{a:x}] is {:x}, not {v:x}", m.ram[a as usize]));
        }
    }
    let did: Vec<Access> = m
        .log
        .iter()
        .copied()
        .filter(|a| "io".contains(a.0))
        .collect();
    if did != ports {
        wrong.push(format!("ports {did:x?}, not {ports:x?}"));
    }
    let cycles = test.get("cycles").and_then(Value::as_array).unwrap().len() as u32;
    if out.cycles != cycles {
        wrong.push(format!("{} T-states, not {cycles}", out.cycles));
    }
    // The suite shows a memory access one T-state into its machine cycle,
    // and a port's two.
    let got: Vec<(u32, char)> = timed
        .accesses
        .iter()
        .zip(&m.log)
        .map(|(t, a)| (t + if "io".contains(a.0) { 2 } else { 1 }, a.0))
        .collect();
    let bus = bus_accesses(test);
    let fetched = bus.len().saturating_sub(m.log.len());
    if bus[fetched..] != got || fetched as u32 != timed.inst.len {
        wrong.push(format!(
            "accesses {got:?} after {}, not {bus:?}",
            timed.inst.len
        ));
    }
    if out.event == Event::Illegal {
        wrong.push("no such opcode".into());
    }
}

/// The whole tests at the start of a file cut short: it is one array, with
/// nothing between one test and the next but a comma.
fn tests(text: &str) -> Vec<Value> {
    let end = text.rfind(",{\"name\":").unwrap_or(text.len());
    let whole = format!("{}]", text[..end].trim_end_matches(']'));
    let Value::Array(tests) = json::parse(&whole).unwrap() else {
        panic!("not a list of tests")
    };
    tests
}

#[test]
fn single_step_tests() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../test-roms/sms/z80");
    let Ok(files) = std::fs::read_dir(&dir) else {
        eprintln!("skipping: run scripts/fetch-test-roms.sh sms");
        return;
    };
    let mut files: Vec<PathBuf> = files.map(|f| f.unwrap().path()).collect();
    files.sort();
    let (mut count, mut failed) = (0, 0);
    for file in &files {
        let mut report = None;
        let mut bad = 0;
        for test in tests(&std::fs::read_to_string(file).unwrap()) {
            let mut wrong = Vec::new();
            run(&test, &mut wrong);
            count += 1;
            if !wrong.is_empty() {
                bad += 1;
                let name = test.get("name").and_then(Value::as_str).unwrap();
                report.get_or_insert(format!("{name}: {}", wrong.join(", ")));
            }
        }
        if let Some(first) = report {
            println!("{bad} failed, such as {first}");
            failed += bad;
        }
    }
    println!("{count} tests of {} opcodes", files.len());
    assert!(files.len() >= 1604, "only {} files", files.len());
    assert_eq!(failed, 0, "of {count} tests");
}
