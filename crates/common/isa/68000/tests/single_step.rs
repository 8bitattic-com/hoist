//! SingleStepTests' 68000 tests, made with MAME's microcoded 68000: each
//! runs one instruction from a random state, and says what the registers,
//! memory and bus did, cycle by cycle. Fetch a sample of them with
//! `scripts/fetch-test-roms.sh genesis` (they are not committed).

use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::{Isa, Size};
use hoist_isa_68000::{self as isa, M68000, exception};
use std::collections::HashMap;
use std::path::PathBuf;

/// A word (or byte) on the bus: when, whether it was written, where, what.
type Access = (u32, bool, u32, u32);

#[derive(Default)]
struct Memory {
    bytes: HashMap<u32, u8>,
    accesses: Vec<Access>,
    /// When the instruction ends.
    end: u32,
    fault: Option<exception::Fault>,
}

impl Memory {
    fn byte(&self, addr: u32) -> u8 {
        self.bytes.get(&(addr & isa::ADDRESS)).copied().unwrap_or(0)
    }

    fn word(&self, addr: u32) -> u32 {
        (self.byte(addr) as u32) << 8 | self.byte(addr + 1) as u32
    }

    /// Whether the access goes ahead: nothing does after a fault.
    fn check(&mut self, bus: u32, size: Size, value: Option<u32>) -> bool {
        if self.fault.is_none() && size != Size::Byte && bus & 1 != 0 {
            self.fault = Some(exception::Fault {
                addr: bus,
                write: value.is_some(),
                value: value.unwrap_or(0),
            });
        }
        self.fault.is_none()
    }

    fn note(&mut self, bus: u32, size: Size, write: bool, value: u32) {
        let at = self.end - isa::access_time(bus);
        let addr = bus & isa::ADDRESS;
        if size == Size::Word {
            self.accesses.push((at, write, addr, value >> 16));
            let next = (addr + 2) & isa::ADDRESS;
            self.accesses.push((at + 4, write, next, value & 0xFFFF));
        } else {
            self.accesses.push((at, write, addr, value));
        }
    }
}

impl Bus for Memory {
    fn read8(&mut self, bus: u32) -> u8 {
        self.read(bus, Size::Byte) as u8
    }
    fn write8(&mut self, bus: u32, v: u8) {
        self.write(bus, Size::Byte, v as u32);
    }
    fn read(&mut self, bus: u32, size: Size) -> u32 {
        let addr = bus & isa::ADDRESS;
        if !self.check(bus, size, None) {
            return 0;
        }
        let v = match size {
            Size::Byte => self.byte(addr) as u32,
            Size::Half => self.word(addr),
            _ => self.word(addr) << 16 | self.word(addr + 2),
        };
        self.note(bus, size, false, v);
        v
    }
    fn write(&mut self, bus: u32, size: Size, v: u32) {
        let addr = bus & isa::ADDRESS;
        if !self.check(bus, size, Some(v)) {
            return;
        }
        let n = size.bytes();
        for i in 0..n {
            let b = (v >> (8 * (n - 1 - i))) as u8;
            self.bytes.insert((addr + i) & isa::ADDRESS, b);
        }
        let v = if size == Size::Word {
            v
        } else {
            v & ((1 << (8 * n)) - 1)
        };
        self.note(bus, size, true, v);
    }
    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        isa::call(func, args)
    }
}

impl exception::Memory for Memory {
    fn write_word(&mut self, addr: u32, value: u16) {
        self.bytes.insert(addr, (value >> 8) as u8);
        self.bytes.insert(addr + 1, value as u8);
    }
    fn read_word(&mut self, addr: u32) -> u16 {
        self.word(addr) as u16
    }
}

/// Little-endian numbers from a test file, which can end anywhere: the
/// sample is only the start of each.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take().map(u8::from_le_bytes)
    }
    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    /// The start of a part of a test: its length and a mark.
    fn part(&mut self, mark: u32) -> Option<()> {
        self.u32()?;
        assert_eq!(self.u32()?, mark, "a damaged test file");
        Some(())
    }
}

struct State {
    /// As the lifter numbers them.
    regs: Vec<u32>,
    pc: u32,
    ram: Vec<(u32, u16)>,
}

impl State {
    fn read(r: &mut Reader) -> Option<State> {
        r.part(0x0123_4567)?;
        let mut regs = vec![0; isa::COUNT];
        for reg in &mut regs[..15] {
            *reg = r.u32()?;
        }
        regs[isa::SYS.0 as usize] = isa::sys::S;
        regs[isa::OSP.0 as usize] = r.u32()?;
        regs[isa::A7.0 as usize] = r.u32()?;
        exception::set_status(&mut regs, r.u32()? as u16);
        // The next word to fetch, two past the instruction.
        let pc = r.u32()?.wrapping_sub(4);
        let prefetch = [r.u32()? as u16, r.u32()? as u16];
        let ram = (0..r.u32()?).map(|_| Some((r.u32()?, r.u16()?)));
        let mut ram: Vec<_> = ram.collect::<Option<_>>()?;
        ram.extend([(pc & isa::ADDRESS, prefetch[0])]);
        ram.extend([(pc.wrapping_add(2) & isa::ADDRESS, prefetch[1])]);
        Some(State { regs, pc, ram })
    }
}

struct Test {
    name: String,
    initial: State,
    last: State,
    cycles: u32,
    /// Data on the bus.
    accesses: Vec<Access>,
    /// A word access to an odd address.
    fault: bool,
}

impl Test {
    /// The next test; `None` at the end of the sample.
    fn read(r: &mut Reader) -> Option<Test> {
        r.part(0xABC1_2367)?;
        r.part(0x89AB_CDEF)?;
        let name = (0..r.u32()?).map(|_| Some(r.u8()? as char));
        let name = name.collect::<Option<String>>()?;
        let initial = State::read(r)?;
        let last = State::read(r)?;
        r.part(0x4567_89AB)?;
        let cycles = r.u32()?;
        let (mut time, mut accesses, mut fault) = (0, Vec::new(), false);
        for _ in 0..r.u32()? {
            let kind = r.u8()?;
            let n = r.u32()?;
            if kind != 0 {
                let code = r.u32()?;
                let (addr, data) = (r.u32()?, r.u32()?);
                let (upper, lower) = (r.u32()?, r.u32()?);
                let (addr, data) = match (upper, lower) {
                    (0, _) => (addr | 1, data & 0xFF),
                    (_, 0) => (addr, data >> 8),
                    _ => (addr, data),
                };
                fault |= kind >= 4;
                if matches!(code, 1 | 5) {
                    match kind {
                        3 => {
                            accesses.push((time, false, addr, data));
                            accesses.push((time + 6, true, addr, data));
                        }
                        _ => accesses.push((time, kind == 1, addr, data)),
                    }
                }
            }
            time += n;
        }
        Some(Test {
            name,
            initial,
            last,
            cycles,
            accesses,
            fault,
        })
    }
}

fn show(regs: &[u32]) -> String {
    let hex: Vec<String> = regs[..17].iter().map(|v| format!("{v:x}")).collect();
    format!("{} sr={:04x}", hex.join(" "), exception::status(regs))
}

/// Run one test. `Err` says what differs.
fn run(test: &Test) -> Result<(), String> {
    let mut mem = Memory::default();
    for &(addr, word) in &test.initial.ram {
        exception::Memory::write_word(&mut mem, addr, word);
    }
    let pc = test.initial.pc;
    let mut regs = Registers::new(isa::REGISTERS);
    regs.values_mut().copy_from_slice(&test.initial.regs);
    let cpu = M68000 { tas_writes: true };
    let inst = cpu.lift(pc, &mut |a| mem.byte(a));
    mem.end = inst.cycles;
    let out = execute(&inst, &mut regs, &mut mem, &mut Scratch::default());
    let mut cycles = out.cycles + regs.get(isa::EXTRA);
    regs.set(isa::EXTRA, 0);
    let mut next = out.next_pc;
    if out.event == Event::Halt && test.initial.regs[isa::SYS.0 as usize] & isa::sys::S == 0 {
        next = exception::stop(regs.values_mut(), &mut mem, pc).unwrap();
        cycles = exception::PRIVILEGE_CYCLES;
    } else if out.event == Event::Halt {
        // The tests' PC is what was fetched last, and nothing more was.
        next = next.wrapping_sub(4);
    }
    let mut problems = Vec::new();
    let fault = mem.fault;
    let failed = fault.is_some() || next & 1 != 0;
    if failed != test.fault {
        problems.push(format!("an address error: {failed}"));
    } else if failed {
        let code = mem.bytes.clone();
        let byte = |a: u32| code.get(&(a & isa::ADDRESS)).copied().unwrap_or(0);
        let word = |a: u32| (byte(a) as u16) << 8 | byte(a + 1) as u16;
        let before = &test.initial.regs;
        let regs = regs.values_mut();
        let to = exception::address_error(regs, &mut mem, &word, &inst, before, fault, next);
        next = to.0.unwrap();
        cycles = to.1;
    }
    // The bus: only checked without an exception, whose accesses the
    // lifter does not time.
    let asm = &inst.asm;
    let vector = test.accesses.iter().any(|a| a.2 < 0x400);
    if !failed && !vector && !asm.contains("(pc") {
        // The two words of a long access can be either way round.
        let split = |a: &[Access]| {
            let mut times: Vec<_> = a.iter().map(|a| (a.0, a.1)).collect();
            let mut data: Vec<_> = a.iter().map(|a| (a.1, a.2, a.3)).collect();
            times.sort_unstable();
            data.sort_unstable();
            (times, data)
        };
        if split(&mem.accesses) != split(&test.accesses) {
            problems.push(format!(
                "bus {:x?}, expected {:x?}",
                mem.accesses, test.accesses
            ));
        }
    }
    if cycles != test.cycles {
        problems.push(format!("{cycles} cycles, expected {}", test.cycles));
    }
    let last = &test.last;
    if (next ^ last.pc) & isa::ADDRESS != 0 {
        problems.push(format!("pc {next:x}, expected {:x}", last.pc));
    }
    if regs.values() != last.regs {
        let (is, not, was) = (regs.values(), &last.regs, &test.initial.regs);
        problems.push(format!(
            "registers\n    {}\nnot {}\nwas {}",
            show(is),
            show(not),
            show(was)
        ));
    }
    let wrong: Vec<_> = last
        .ram
        .iter()
        // The top byte of the address that failed is not kept.
        .filter(|&&(a, _)| {
            !(failed && a == last.regs[isa::A7.0 as usize].wrapping_add(2) & isa::ADDRESS)
        })
        .filter(|&&(a, v)| mem.word(a) != v as u32)
        .map(|&(a, v)| format!("{a:x}: {:04x} not {v:04x}", mem.word(a)))
        .collect();
    if !wrong.is_empty() {
        problems.push(format!("memory {}", wrong.join(", ")));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{asm}: {}", problems.join("; ")))
    }
}

#[test]
fn single_step_tests() {
    let dir = std::env::var_os("HOIST_TEST_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../test-roms"))
        .join("genesis/68000");
    let Ok(files) = std::fs::read_dir(&dir) else {
        eprintln!(
            "skipping: {} not found (run scripts/fetch-test-roms.sh)",
            dir.display()
        );
        return;
    };
    let only = std::env::var("HOIST_ONLY").ok();
    let mut paths: Vec<PathBuf> = files.map(|f| f.unwrap().path()).collect();
    paths.sort();
    let (mut ran, mut failed) = (0, Vec::new());
    for path in &paths {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if only.as_ref().is_some_and(|o| *o != name) {
            continue;
        }
        let bytes = std::fs::read(path).unwrap();
        let mut reader = Reader(&bytes[8..]);
        let (mut n, mut bad) = (0, Vec::new());
        while let Some(test) = Test::read(&mut reader) {
            n += 1;
            if let Err(e) = run(&test) {
                bad.push(format!("{}\n  {e}", test.name));
            }
        }
        ran += n;
        if !bad.is_empty() {
            failed.push(format!(
                "{name}: {} of {n} fail, the first:\n{}",
                bad.len(),
                bad[0]
            ));
        }
    }
    println!("{ran} tests of {} files", paths.len());
    assert!(ran > 0, "no tests in {}", dir.display());
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
