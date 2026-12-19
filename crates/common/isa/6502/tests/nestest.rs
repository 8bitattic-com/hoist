//! Runs nestest in its automated mode (start at $C000) and checks every
//! instruction against the reference log: registers, P, S and cycle count.
//!
//! Fetch the ROM and log with `scripts/fetch-test-roms.sh` (not committed).
//! The log's first 5003 lines cover the official opcodes; the rest use
//! unofficial ones, which are not lifted yet.

use hoist_interp::{Bus, Registers, Scratch, execute};
use hoist_ir::{Exit, Isa};
use hoist_isa_6502::*;
use std::path::PathBuf;

const OFFICIAL_LINES: usize = 5003;

struct Nes {
    ram: [u8; 0x800],
    prg: Vec<u8>,
}

impl Bus for Nes {
    fn read8(&mut self, a: u32) -> u8 {
        match a & 0xFFFF {
            a @ 0..=0x1FFF => self.ram[a as usize & 0x7FF],
            a @ 0x8000.. => self.prg[(a as usize - 0x8000) % self.prg.len()],
            _ => 0xFF,
        }
    }
    fn write8(&mut self, a: u32, v: u8) {
        if a & 0xFFFF < 0x2000 {
            self.ram[a as usize & 0x7FF] = v;
        }
    }
}

fn field(line: &str, key: &str) -> u32 {
    let at = line.find(key).unwrap_or_else(|| panic!("{key} in {line}")) + key.len();
    let rest = &line[at..];
    let end = rest.find(' ').unwrap_or(rest.len());
    let text = &rest[..end];
    if key == "CYC:" {
        text.parse().unwrap()
    } else {
        u32::from_str_radix(text, 16).unwrap()
    }
}

#[test]
fn nestest_official_opcodes() {
    let dir = std::env::var_os("HOIST_TEST_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../test-roms"));
    let (Ok(rom), Ok(log)) = (
        std::fs::read(dir.join("nes/nestest/nestest.nes")),
        std::fs::read_to_string(dir.join("nes/nestest/nestest.log")),
    ) else {
        eprintln!("skipping: test-roms/nes/nestest/ not found (run scripts/fetch-test-roms.sh)");
        return;
    };
    let prg_banks = rom[4] as usize;
    let mut bus = Nes {
        ram: [0; 0x800],
        prg: rom[16..16 + prg_banks * 0x4000].to_vec(),
    };
    let mut regs = Registers::new(REGISTERS);
    regs.set(S, 0xFD);
    regs.set(FI, 1);
    let mut scratch = Scratch::default();
    let (mut pc, mut cyc) = (0xC000u32, 7u32);

    for (n, line) in log.lines().take(OFFICIAL_LINES).enumerate() {
        let want_pc = u32::from_str_radix(&line[..4], 16).unwrap();
        let p = pack_p(
            regs.get(FC),
            regs.get(FZ),
            regs.get(FI),
            regs.get(FD),
            regs.get(FV),
            regs.get(FN),
        );
        let got = (
            pc,
            regs.get(A),
            regs.get(X),
            regs.get(Y),
            p as u32,
            regs.get(S),
            cyc,
        );
        let want = (
            want_pc,
            field(line, "A:"),
            field(line, "X:"),
            field(line, "Y:"),
            field(line, "P:"),
            field(line, "SP:"),
            field(line, "CYC:"),
        );
        assert_eq!(got, want, "line {}: {line}", n + 1);

        let mut fetch = |a: u32| bus.read8(a);
        let inst = Mos6502.lift(pc, &mut fetch);
        assert_ne!(inst.exit, Exit::Illegal, "line {}: {line}", n + 1);
        let out = execute(&inst, &mut regs, &mut bus, &mut scratch);
        cyc += out.cycles + regs.get(EXTRA);
        regs.set(EXTRA, 0);
        pc = out.next_pc;
    }
    // nestest leaves its result codes in $02 and $03: 0 means every test passed.
    assert_eq!((bus.ram[2], bus.ram[3]), (0, 0));
}
