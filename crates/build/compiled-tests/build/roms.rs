//! Which test ROMs are compiled, for the build script and the tests.

/// The ROMs in a folder, or one, and how many frames each is run for.
pub struct Suite {
    pub console: &'static str,
    /// From the console's folder.
    pub path: &'static str,
    pub frames: u32,
}

const fn suite(console: &'static str, path: &'static str, frames: u32) -> Suite {
    Suite {
        console,
        path,
        frames,
    }
}

/// Not all there are: enough to run every kind of instruction, interrupts at
/// every point, bank switching, and code in RAM. The others of a suite have
/// much the same code.
pub const SUITES: &[Suite] = &[
    suite("gb", "blargg/cpu_instrs/cpu_instrs.gb", 3400),
    suite("gb", "blargg/instr_timing", 300),
    suite("gb", "blargg/mem_timing-2/mem_timing.gb", 400),
    suite("gb", "blargg/halt_bug.gb", 300),
    suite("gb", "blargg/interrupt_time", 300),
    suite("gb", "dmg-acid2", 60),
    suite("gb", "cgb-acid2", 60),
    suite("gb", "mooneye-test-suite/acceptance/ppu", 200),
    suite("gb", "mooneye-test-suite/acceptance/timer", 200),
    suite("gb", "mooneye-test-suite/emulator-only/mbc1", 200),
    suite("nes", "cpu", 1500),
    suite("nes", "nestest", 300),
    suite("nes", "mmc3", 300),
    suite("nes", "ppu/vbl_nmi", 300),
    suite("snes", "cputest-full.sfc", 1500),
    suite("snes", "spctest.sfc", 600),
    suite("sms", "SMSTestSuite.sms", 600),
    suite("sms", "VDPTEST.sms", 600),
    suite("n64", "CPUTest/CP0", 60),
    suite("n64", "CPUTest/CP1/COP1FullMode", 60),
    suite("n64", "CPUTest/CP1/TIMINGNTSC", 60),
    suite("n64", "CPUTest/CPU/LOADSTORE/LD", 60),
    suite("n64", "CPUTest/CPU/LOADSTORE/LL_LLD_SC_SCD", 60),
    suite("n64", "CPUTest/CPU/TIMINGNTSC", 60),
    suite("n64", "CPUTest/Exceptions/Compare", 60),
    suite("n64", "CPUTest/Exceptions/Syscall", 60),
    suite("n64", "CPUTest/Exceptions/TLB/ExceptionTLBReadMiss.n64", 60),
    suite("n64", "CPUTest/Exceptions/Trap", 60),
    suite("n64", "CPUTest/Exceptions/Unaligned", 60),
    suite("n64", "CPUTest/Exceptions/VIIntr", 60),
    suite("n64", "Interrupt", 60),
    suite("n64", "RSPTest/CP2/LOADSTORE/TransposeMatrixVMOV", 60),
    suite("n64", "RSPTest/CP2/SORT", 60),
    suite("n64", "RSPTest/CPU/SUB", 60),
    suite(
        "n64",
        "RSPTest/DMAAlignment-SP/DMAAlignment-SP-FROM.N64",
        60,
    ),
    suite("n64", "RSPTest/MEM", 60),
    suite("n64", "RSPTest/XBUS", 60),
    suite("gba", "fuzzarm", 800),
    suite("gba", "hw-test/irq-delay.gba", 400),
    suite("gba", "jsmolka", 400),
];

/// Left out of those: most of each is empty, which decodes as code, so it
/// takes ten times as long to compile as the others and shows no more.
pub const TOO_LONG: &[&str] = &[
    "bits_bank2.gb",
    "div_write.gb",
    "hblank_ly_scx_timing-GS.gb",
    "intr_2_mode0_timing_sprites.gb",
];
