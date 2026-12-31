//! The Nintendo 64's memory map and the hardware on it: RDRAM, the cart,
//! the MI's interrupts, the devices, and the boot.
//!
//! Hardware is caught up lazily, as on the PlayStation: [`Machine::sync`]
//! runs every device up to the clock, which happens when the CPU touches
//! I/O and when [`Machine::due`], the next time any device needs a look,
//! is reached. Memory is big-endian, as the console's.

use crate::ai::Ai;
use crate::cart::{Cic, Header, Region};
use crate::code::CodeWatch;
use crate::cop0::{Cop0, status};
use crate::fpu::Fpu;
use crate::pi::Pi;
use crate::rdp::Dp;
use crate::rsp::{Events, RspCore, Sp, status as sp_status};
use crate::save::{Save, SaveKind};
use crate::si::{self, Si};
use crate::vi::{self, Vi};
use hoist_core::Misses;
use hoist_core::ram_code::PageLog;
use hoist_interp::Bus;
use hoist_ir::Size;
use hoist_isa_vr4300 as isa;

/// The CPU's clock.
pub const CPU_HZ: u64 = 93_750_000;
/// CPU cycles the RSP runs at most before the CPU looks again.
const RSP_SLICE: u64 = 1500;

/// RDRAM, with the Expansion Pak.
pub const RDRAM_SIZE: usize = 8 * 1024 * 1024;

/// The cart's save memory, on the PI's domain 2.
const DOMAIN_2: u32 = 0x0800_0000;
const DOMAIN_2_END: u32 = 0x0FFF_FFFF;

/// The MI's interrupt bits.
pub mod mi {
    pub const SP: u32 = 1 << 0;
    pub const SI: u32 = 1 << 1;
    pub const AI: u32 = 1 << 2;
    pub const VI: u32 = 1 << 3;
    pub const PI: u32 = 1 << 4;
    pub const DP: u32 = 1 << 5;
}

/// The ISViewer's buffer, where development carts print (as test ROMs do).
const ISV_BASE: u32 = 0x13FF_0000;
const ISV_SIZE: usize = 0x1_0000;

/// `N` zeros, made on the heap: RDRAM doesn't fit on the stack. A memory is
/// an array so that an address known to be in it needs no other check.
pub fn zeros<const N: usize>() -> Box<[u8; N]> {
    let bytes = vec![0; N].into_boxed_slice();
    bytes.try_into().expect("N bytes")
}

pub struct Machine {
    /// CPU cycles since power-on.
    pub clock: u64,
    pub rdram: Box<[u8; RDRAM_SIZE]>,
    pub rom: &'static [u8],
    /// The memory the cart saves in, if it has any.
    pub save: Option<Save>,
    pub region: Region,
    pub cic: Cic,
    /// Where the game starts.
    pub entry: u32,
    pub cop0: Cop0,
    pub fpu: Fpu,
    pub sp: Sp,
    pub rsp: RspCore,
    /// RCP cycles the RSP has run (or sat halted) for.
    rsp_cycles: u64,
    pub dp: Dp,
    pub vi: Vi,
    pub ai: Ai,
    pub pi: Pi,
    pub si: Si,
    pub mi_intr: u32,
    pub mi_mask: u32,
    mi_mode: u32,
    ri: [u32; 8],
    rdram_regs: [u32; 10],
    /// The clock the timer interrupt is next due at.
    timer_due: u64,
    /// The clock the VI interrupt is next due at.
    vi_intr_due: u64,
    /// The clock the AI has played up to, in VI clocks.
    ai_vi_clocks: u64,
    isv: Vec<u8>,
    /// Text the game printed through the ISViewer, for tests.
    pub tty: Vec<u8>,
    /// Which RDRAM words compiled code came from.
    pub code: CodeWatch,
    /// What the CPU's interpreter ran, when set, with the pages of RDRAM it
    /// ran from and the pages of IMEM the RSP's did.
    pub misses: Option<Misses<PageLog>>,
    /// A field ended: the frame is done.
    pub frame_done: bool,
    /// Something changed when the hardware next needs a look, or an
    /// interrupt may now be due.
    pub replan: bool,
}

impl Machine {
    /// The console with `rom` (in the console's byte order) in its slot,
    /// booted as the PIF and the cart's boot code would leave it.
    pub fn new(rom: &'static [u8]) -> Result<Machine, String> {
        let header = Header::parse(rom).ok_or("not an N64 ROM image")?;
        // Homebrew may have no valid check: boot it as the common chip.
        let cic = Cic::detect(rom).unwrap_or(Cic::X102);
        let entry = header.start(cic)?;
        let region = header.region();
        let mut m = Machine {
            clock: 0,
            rdram: zeros(),
            rom,
            save: SaveKind::of(rom).map(Save::new),
            region,
            cic,
            entry,
            cop0: Cop0::new(),
            fpu: Fpu::default(),
            sp: Sp::new(),
            rsp: RspCore::new(),
            rsp_cycles: 0,
            dp: Dp::default(),
            vi: Vi::new(region),
            ai: Ai::new(),
            pi: Pi::new(header.pi_config),
            si: Si::new(cic == Cic::X105),
            mi_intr: 0,
            mi_mask: 0,
            mi_mode: 0,
            ri: [0x0E, 0x40, 0, 0x14, 0x0006_3634, 0, 0, 0],
            rdram_regs: [0; 10],
            timer_due: u64::MAX,
            vi_intr_due: 0,
            ai_vi_clocks: 0,
            isv: vec![0; ISV_SIZE],
            tty: Vec::new(),
            code: CodeWatch::default(),
            misses: None,
            frame_done: false,
            replan: true,
        };
        m.boot();
        m.vi_intr_due = m.vi.intr_due(0);
        Ok(m)
    }

    /// What the boot leaves: the game's first MiB in RDRAM at its entry,
    /// the end of the boot code and the variables libultra reads in low
    /// RDRAM, and the CPU's state.
    fn boot(&mut self) {
        if let Some((code, to)) = self.cic.boot_code_in_ram()
            && let Some(code) = self.rom.get(code)
        {
            self.rdram[to..to + code.len()].copy_from_slice(code);
        }
        let dst = (self.entry & 0x1FFF_FFFF) as usize;
        let src = self.rom.get(0x1000..).unwrap_or(&[]);
        let n = src.len().min(0x10_0000).min(RDRAM_SIZE - dst);
        self.rdram[dst..dst + n].copy_from_slice(&src[..n]);
        let cic_id: u32 = match self.cic {
            Cic::X102 => 6102,
            Cic::X103 => 6103,
            Cic::X105 => 6105,
            Cic::X106 => 6106,
        };
        let mem_size_at = if self.cic == Cic::X105 { 0x3F0 } else { 0x318 };
        for (at, v) in [
            (0x300, self.tv_type()),
            (0x304, 0),
            (0x308, 0xB000_0000),
            (0x30C, 0),
            (0x310, cic_id),
            (0x314, 0),
            (mem_size_at, RDRAM_SIZE as u32),
        ] {
            self.rdram[at..at + 4].copy_from_slice(&v.to_be_bytes());
        }
        // Coprocessor 0 as a console leaves it after its boot code (the
        // values PeterLemon's exception tests read on one).
        let c = &mut self.cop0.r;
        c[isa::cop0::STATUS as usize] = 0x2410_00E0;
        c[isa::cop0::CAUSE as usize] = 0xB000_007C;
        c[isa::cop0::EPC as usize] = u64::MAX;
        c[isa::cop0::ERROR_EPC as usize] = u64::MAX;
        c[isa::cop0::BAD_VADDR as usize] = u64::MAX;
        c[isa::cop0::CONTEXT as usize] = 0x007F_FFF0;
        self.fpu.fr = true;
        let (fill, first) = self.cic.sp_memory();
        for memory in [&mut self.sp.dmem, &mut self.sp.imem] {
            for w in memory.as_chunks_mut::<4>().0 {
                *w = fill.to_be_bytes();
            }
        }
        self.sp.imem[..4].copy_from_slice(&first.to_be_bytes());
        // The boot code's last DMA (the game) and read (the header's entry).
        self.pi.dram_addr = dst as u32 + 0x10_0000;
        self.pi.cart_addr = 0x1000_000C;
    }

    /// The TV type, as the boot numbers it.
    fn tv_type(&self) -> u32 {
        match self.region {
            Region::Ntsc => 1,
            Region::Pal => 0,
        }
    }

    /// The registers the boot leaves the game: the stack in DMEM, the
    /// cart type, TV type, reset type, seed and version in s3 to s7.
    pub fn boot_registers(&self) -> [(u32, u64); 6] {
        [
            (29, 0xFFFF_FFFF_A400_1FF0),
            (19, 0),
            (20, self.tv_type() as u64),
            (21, 0),
            (22, self.cic.seed() as u64),
            (23, 0),
        ]
    }

    /// The RCP's interrupt line to the CPU.
    pub fn rcp_line(&self) -> bool {
        self.mi_intr & self.mi_mask != 0
    }

    pub fn raise(&mut self, bit: u32) {
        self.mi_intr |= bit;
        self.replan = true;
    }

    pub fn lower(&mut self, bit: u32) {
        self.mi_intr &= !bit;
        self.replan = true;
    }

    /// The physical address of `vaddr`, if it is mapped.
    pub fn phys(&self, vaddr: u32) -> Option<u32> {
        match vaddr >> 29 {
            4 | 5 => Some(vaddr & 0x1FFF_FFFF),
            _ => self.cop0.translate(vaddr),
        }
    }

    /// Read without side effects or cost (for lifting code).
    pub fn peek(&self, vaddr: u32) -> u8 {
        let Some(p) = self.phys(vaddr) else { return 0 };
        let p = p as usize;
        match p {
            _ if p < RDRAM_SIZE => self.rdram[p],
            0x0400_0000..=0x0400_0FFF => self.sp.dmem[p & 0xFFF],
            0x0400_1000..=0x0400_1FFF => self.sp.imem[p & 0xFFF],
            0x1000_0000..=0x1FBF_FFFF => self.rom.get(p - 0x1000_0000).copied().unwrap_or(0),
            _ => 0,
        }
    }

    /// The two words of code at `pc`, as [`Machine::peek`] reads them.
    pub fn words(&self, pc: u32) -> u64 {
        // In one page, the TLB is only looked up once.
        if pc & 0xFFF <= 0xFF8
            && let Some(p) = self.phys(pc)
            && let Some(b) = self.rdram.get(p as usize..p as usize + 8)
        {
            return u64::from_be_bytes(b.try_into().expect("8 bytes"));
        }
        (0..8).fold(0, |v, i| v << 8 | self.peek(pc.wrapping_add(i)) as u64)
    }

    /// The next clock any device needs a look at.
    pub fn due(&self) -> u64 {
        let mut t = self.vi.field_due().min(self.vi_intr_due);
        t = t.min(self.timer_due);
        if let Some(b) = self.pi.busy_until {
            t = t.min(b);
        }
        if let Some(b) = self.si.busy_until {
            t = t.min(b);
        }
        if self.sp.status & sp_status::HALT == 0 {
            t = t.min(self.clock + RSP_SLICE);
        }
        if let Some(v) = self.ai.until_end() {
            t = t.min(self.clock + (v * CPU_HZ).div_ceil(self.vi.hz()));
        }
        t.max(self.clock + 1)
    }

    /// Run the RSP up to the clock (two thirds of the CPU's).
    fn run_rsp(&mut self) {
        let target = self.clock * 2 / 3;
        if self.sp.status & sp_status::HALT != 0 || target <= self.rsp_cycles {
            self.rsp_cycles = self.rsp_cycles.max(target);
            return;
        }
        let mut events = Events::default();
        let ran = self.rsp.run(
            &mut self.sp,
            &mut self.dp,
            &mut self.rdram[..],
            target - self.rsp_cycles,
            &mut events,
            self.misses.as_mut().map(|m| &mut m.log),
        );
        self.rsp_cycles = if self.sp.status & sp_status::HALT != 0 {
            target
        } else {
            self.rsp_cycles + ran
        };
        self.sp_written();
        self.sp_irq(events.sp_irq);
        if events.dp_irq {
            self.raise(mi::DP);
        }
    }

    /// Set or clear the SP interrupt, if either.
    fn sp_irq(&mut self, set: Option<bool>) {
        match set {
            Some(true) => self.raise(mi::SP),
            Some(false) => self.lower(mi::SP),
            None => {}
        }
    }

    /// Tell the code watch what SP DMA wrote to RDRAM.
    fn sp_written(&mut self) {
        for (a, len) in self.sp.written.drain(..) {
            self.code.written_range(a, len);
        }
    }

    /// Catch every device up to the clock.
    pub fn sync(&mut self) {
        self.run_rsp();
        let clock = self.clock;
        // Audio, in the VI's clock.
        let hz = self.vi.hz();
        let vi_now = clock as u128 * hz as u128 / CPU_HZ as u128;
        let vi_now = vi_now as u64;
        if vi_now > self.ai_vi_clocks {
            let n = vi_now - self.ai_vi_clocks;
            self.ai_vi_clocks = vi_now;
            self.ai.run(n, hz, &self.rdram[..]);
        }
        if std::mem::take(&mut self.ai.irq) {
            self.raise(mi::AI);
        }
        // The VI interrupt, once a field at its line; then the field's end.
        if self.vi_intr_due <= clock {
            self.raise(mi::VI);
            self.vi_intr_due = u64::MAX;
        }
        if self.vi.field_due() <= clock {
            let at = self.vi.field_due();
            // What the RDP has queued is drawn by the time a field is shown.
            self.dp.flush(&mut self.rdram[..]);
            self.vi.show(&self.rdram[..]);
            self.vi.next_field(at);
            self.frame_done = true;
        }
        if self.vi_intr_due == u64::MAX {
            self.vi_intr_due = self.vi.intr_due(clock);
        }
        if self.timer_due <= clock {
            self.cop0.timer();
            self.timer_due = self.cop0.compare_due(clock);
        }
        if self.pi.busy_until.is_some_and(|t| t <= clock) {
            self.pi.busy_until = None;
            self.raise(mi::PI);
        }
        if self.si.busy_until.is_some_and(|t| t <= clock) {
            self.si.busy_until = None;
            self.raise(mi::SI);
        }
    }

    /// Plan the timer after `Count` or `Compare` changed.
    fn plan_timer(&mut self) {
        self.timer_due = self.cop0.compare_due(self.clock);
        self.replan = true;
    }

    /// A word of I/O at physical `p`.
    fn io_read(&mut self, p: u32) -> u32 {
        self.sync();
        let clock = self.clock;
        match p {
            0x0404_0000..=0x0404_001F => self.sp.read(p & 0x1F),
            0x0408_0000 => self.sp.pc,
            0x0410_0000..=0x0410_001F => self.dp.read(p & 0x1F),
            0x0430_0000 => self.mi_mode,
            0x0430_0004 => 0x0202_0102,
            0x0430_0008 => self.mi_intr,
            0x0430_000C => self.mi_mask,
            0x0440_0000..=0x0440_0037 => {
                let i = ((p & 0x3F) >> 2) as usize;
                if i == vi::V_CURRENT {
                    self.vi.v_current(clock)
                } else {
                    self.vi.regs[i]
                }
            }
            0x0450_0000..=0x0450_0017 => self.ai.read(p & 0x1F),
            0x0460_0000 => self.pi.dram_addr,
            0x0460_0004 => self.pi.cart_addr,
            // The lengths read back as 0x7F, whatever was written.
            0x0460_0008 => 0x7F,
            0x0460_000C => self.pi.len_read,
            0x0460_0010 => self.pi.status(clock) | ((self.mi_intr & mi::PI != 0) as u32) << 3,
            0x0460_0014..=0x0460_0033 => self.pi.bsd[((p - 0x0460_0014) >> 2) as usize],
            0x0470_0000..=0x0470_001F => self.ri[((p & 0x1F) >> 2) as usize],
            0x0480_0000 => self.si.dram_addr,
            0x0480_0018 => self.si.status(clock, self.mi_intr & mi::SI != 0),
            0x03F0_0000..=0x03FF_FFFF => self.rdram_regs[((p & 0x3F) >> 2) as usize % 10],
            _ => 0,
        }
    }

    fn io_write(&mut self, p: u32, v: u32) {
        self.sync();
        self.replan = true;
        match p {
            0x0404_0000..=0x0404_001F => {
                let irq = self.sp.write(p & 0x1F, v, &mut self.rdram[..]);
                self.sp_irq(irq);
                self.sp_written();
            }
            0x0408_0000 => self.sp.pc = v & 0xFFC,
            0x0410_0000..=0x0410_001F => {
                if self
                    .dp
                    .write(p & 0x1F, v, &mut self.rdram[..], &self.sp.dmem[..])
                {
                    self.raise(mi::DP);
                }
            }
            0x0430_0000 => {
                let mut m = self.mi_mode & !0x7F | v & 0x7F;
                for (bit, clear) in [(7, 7), (8, 9), (9, 12)] {
                    if v & (1 << clear) != 0 {
                        m &= !(1 << bit);
                    }
                    if v & (1 << (clear + 1)) != 0 {
                        m |= 1 << bit;
                    }
                }
                self.mi_mode = m;
                if v & (1 << 11) != 0 {
                    self.lower(mi::DP);
                }
            }
            0x0430_000C => {
                for i in 0..6 {
                    if v & (1 << (i * 2)) != 0 {
                        self.mi_mask &= !(1 << i);
                    }
                    if v & (1 << (i * 2 + 1)) != 0 {
                        self.mi_mask |= 1 << i;
                    }
                }
            }
            0x0440_0000..=0x0440_0037 => {
                let i = ((p & 0x3F) >> 2) as usize;
                if i == vi::V_CURRENT {
                    self.lower(mi::VI);
                } else {
                    self.vi.write(i, v);
                    self.vi_intr_due = self.vi.intr_due(self.clock);
                }
            }
            0x0450_0000..=0x0450_0017 => {
                if p & 0x1F == 0x0C {
                    self.lower(mi::AI);
                }
                self.ai.write(p & 0x1F, v);
                if std::mem::take(&mut self.ai.irq) {
                    self.raise(mi::AI);
                }
            }
            0x0460_0000 => self.pi.dram_addr = v & 0x00FF_FFFE,
            0x0460_0004 => self.pi.cart_addr = v & 0xFFFF_FFFE,
            // RD_LEN reads RDRAM, to the cart; WR_LEN writes RDRAM, from the cart.
            0x0460_0008 => self.pi_dma(v & 0x00FF_FFFF, true),
            0x0460_000C => self.pi_dma(v & 0x00FF_FFFF, false),
            0x0460_0010 => {
                if v & 1 != 0 {
                    self.pi.busy_until = None;
                    self.pi.error = false;
                }
                if v & 2 != 0 {
                    self.lower(mi::PI);
                }
            }
            0x0460_0014..=0x0460_0033 => {
                let i = ((p - 0x0460_0014) >> 2) as usize;
                self.pi.bsd[i] = v & [0xFF, 0xFF, 0x0F, 0x03][i % 4];
            }
            0x0470_0000..=0x0470_001F => self.ri[((p & 0x1F) >> 2) as usize] = v,
            0x0480_0000 => self.si.dram_addr = v & 0x00FF_FFF8,
            0x0480_0004 => self.si_dma(false),
            0x0480_0010 => self.si_dma(true),
            0x0480_0018 => self.lower(mi::SI),
            0x03F0_0000..=0x03FF_FFFF => self.rdram_regs[((p & 0x3F) >> 2) as usize % 10] = v,
            _ => {}
        }
    }

    /// A PI DMA of `len + 1` bytes: from the cart to RDRAM, or (`to_cart`)
    /// the other way (to save memory: nothing else in it can be written).
    ///
    /// A transfer to RDRAM goes in blocks of up to 128 bytes that stay in
    /// a 2 KiB RDRAM page, as n64brew describes the hardware: the first
    /// block counts its length from the start of its RDRAM doubleword, so
    /// that many fewer bytes of it are written, and the RDRAM address then
    /// rounds up to a doubleword. Later blocks of an odd length write one
    /// byte more, as the bus moves 16 bits at a time.
    fn pi_dma(&mut self, len: u32, to_cart: bool) {
        let total = len + 1;
        let start = self.pi.cart_addr;
        let mut dram = self.pi.dram_addr;
        let mut cart = start;
        let misalign = dram & 7;
        let mut left = total;
        let mut first = true;
        while left > 0 {
            let skip = if first { misalign } else { 0 };
            let room = 0x800 - (dram & 0x7FF);
            let block = left.min(128 - skip).min(room);
            let written = if first {
                block.saturating_sub(skip)
            } else {
                block + (block & 1)
            };
            if to_cart {
                let from = (dram as usize).min(RDRAM_SIZE);
                let to = (from + (block + (block & 1)) as usize).min(RDRAM_SIZE);
                if let Some(save) = &mut self.save
                    && let DOMAIN_2..=DOMAIN_2_END = cart
                {
                    save.write(cart - DOMAIN_2, &self.rdram[from..to], self.clock);
                }
            } else {
                let at = cart.wrapping_sub(start);
                for i in 0..written {
                    let b = self.cart_byte(start, at.wrapping_add(i));
                    if let Some(d) = self.rdram.get_mut((dram + i) as usize) {
                        *d = b;
                    }
                }
                self.code.written_range(dram, written);
            }
            left -= block;
            cart = cart.wrapping_add(block + (block & 1));
            dram += block;
            if first {
                dram = (dram + 7) & !7;
            }
            first = false;
        }
        self.pi.dram_addr = dram & 0x00FF_FFFE;
        self.pi.cart_addr = cart & 0xFFFF_FFFE;
        // Short transfers' length reads back less the misalignment.
        self.pi.len_read = if total < 8 { 0x7F - misalign } else { 0x7F };
        self.pi.busy_until = Some(self.clock + self.pi.cycles(start, total));
    }

    /// Byte `i` of a read from the cart that starts at `start`: of its ROM,
    /// or of its save memory.
    fn cart_byte(&self, start: u32, i: u32) -> u8 {
        let p = start.wrapping_add(i);
        match start {
            DOMAIN_2..=DOMAIN_2_END => {
                let save = self.save.as_ref();
                save.and_then(|s| s.read(start - DOMAIN_2, i, self.clock))
                    // With nothing there, the bus still holds the address.
                    .unwrap_or(((start & 0xFFFE) >> (8 * (1 - (p & 1)))) as u8)
            }
            _ => self.rom_byte(p),
        }
    }

    fn rom_byte(&self, p: u32) -> u8 {
        match p {
            0x1000_0000..=0x1FBF_FFFF => match self.rom.get((p - 0x1000_0000) as usize) {
                Some(&b) => b,
                // Past the ROM's end the bus reads back each halfword's address.
                None => ((p & !1) >> (8 * (1 - (p & 1))) & 0xFF) as u8,
            },
            _ => 0,
        }
    }

    /// A PIF DMA of its 64 bytes: from RDRAM to the PIF (`to_pif`), which
    /// then acts on them, or back, once the PIF has run the joybus. Past the
    /// end of RDRAM it reads zeros, and writes nothing.
    fn si_dma(&mut self, to_pif: bool) {
        let a = self.si.dram_addr as usize;
        if to_pif {
            for (i, b) in self.si.ram.iter_mut().enumerate() {
                *b = self.rdram.get(a + i).copied().unwrap_or(0);
            }
            self.si.written();
        } else {
            self.si.exchange(self.save.as_mut(), self.clock);
            for (i, &b) in self.si.ram.iter().enumerate() {
                if let Some(d) = self.rdram.get_mut(a + i) {
                    *d = b;
                }
            }
            self.code.written_range(a as u32, 64);
        }
        self.si.busy_until = Some(self.clock + si::DMA_CYCLES);
    }

    /// Whether physical `p` is in the ISViewer's buffer. A cart as big as
    /// the space below it has its ROM there instead.
    fn in_isv(&self, p: u32) -> bool {
        p >= ISV_BASE
            && p < ISV_BASE + ISV_SIZE as u32
            && self.rom.len() <= (ISV_BASE - 0x1000_0000) as usize
    }

    /// Read `size` bytes at physical `p`.
    fn read_phys(&mut self, p: u32, size: Size) -> u32 {
        let pu = p as usize;
        let n = size.bytes() as usize;
        let be = |s: &[u8], a: usize| -> u32 {
            let a = a & !(n - 1);
            s[a..a + n].iter().fold(0u32, |v, &b| v << 8 | b as u32)
        };
        match p {
            _ if pu < RDRAM_SIZE => be(&self.rdram[..], pu),
            0x0400_0000..=0x0403_FFFF => {
                // What a running RSP has done by now.
                self.run_rsp();
                let (mem, a) = self.sp.mem(p);
                be(mem, a)
            }
            0x1000_0000..=0x1FBF_FFFF if self.in_isv(p) => be(&self.isv, (p - ISV_BASE) as usize),
            DOMAIN_2..=0x1FBF_FFFF => {
                let word = |a: u32| (0..4).fold(0, |v, i| v << 8 | self.cart_byte(a, i) as u32);
                match n {
                    4 => word(p & !3),
                    // The bus reads only words: a narrower read gets the top
                    // half of the word at the next halfword's, as consoles do.
                    _ => {
                        let half = word((p + 2) & !3) >> 16;
                        match n {
                            2 => half,
                            _ if p & 1 == 0 => half >> 8,
                            _ => half & 0xFF,
                        }
                    }
                }
            }
            0x1FC0_07C0..=0x1FC0_07FF => be(&self.si.ram, pu & 0x3F),
            _ => {
                // Registers are words; narrower reads take part of one.
                let w = self.io_read(p & !3);
                let shift = (4 - n - (pu & 3 & !(n - 1))) * 8;
                if n == 4 {
                    w
                } else {
                    w >> shift & ((1 << (8 * n)) - 1)
                }
            }
        }
    }

    /// Write the low `size` bytes of `v` at physical `p`. Outside RDRAM and
    /// the cart everything is written a word at a time, whatever the size:
    /// `v`, all 32 bits of it, shifted to where the narrower value goes.
    fn write_phys(&mut self, p: u32, size: Size, v: u32) {
        let pu = p as usize;
        let n = size.bytes() as usize;
        let put = |s: &mut [u8], a: usize| {
            let a = a & !(n - 1);
            for i in 0..n {
                s[a + i] = (v >> (8 * (n - 1 - i))) as u8;
            }
        };
        let word = v << ((4 - n - (pu & 3 & !(n - 1))) * 8);
        let put_word = |s: &mut [u8], a: usize| {
            let a = a & !3;
            s[a..a + 4].copy_from_slice(&word.to_be_bytes());
        };
        match p {
            _ if pu < RDRAM_SIZE => {
                put(&mut self.rdram[..], pu);
                self.code.written(p);
            }
            0x0400_0000..=0x0403_FFFF => {
                self.run_rsp();
                let (mem, a) = self.sp.mem(p);
                put_word(mem, a);
                if p & 0x1000 != 0 {
                    self.sp.imem_written();
                }
            }
            0x1000_0000..=0x1FBF_FFFF => {
                if self.in_isv(p) {
                    let a = (p - ISV_BASE) as usize;
                    put(&mut self.isv, a);
                    // Writing the length prints the buffer from 0x20.
                    if a & !3 == 0x14 {
                        let len = (v as usize).min(ISV_SIZE - 0x20);
                        let text = self.isv[0x20..0x20 + len].to_vec();
                        self.tty.extend_from_slice(&text);
                    }
                }
            }
            DOMAIN_2..=DOMAIN_2_END => {
                if let Some(save) = &mut self.save {
                    save.write((p & !3) - DOMAIN_2, &word.to_be_bytes(), self.clock);
                }
            }
            0x1FC0_07C0..=0x1FC0_07FF => {
                put_word(&mut self.si.ram, pu & 0x3F);
                self.si.written();
            }
            _ => self.io_write(p & !3, word),
        }
    }
}

impl Bus for Machine {
    fn read8(&mut self, addr: u32) -> u8 {
        self.read(addr, Size::Byte) as u8
    }

    fn write8(&mut self, addr: u32, value: u8) {
        self.write(addr, Size::Byte, value as u32);
    }

    fn store8(&mut self, addr: u32, value: u32) {
        self.write(addr, Size::Byte, value);
    }

    fn read(&mut self, addr: u32, size: Size) -> u32 {
        match self.phys(addr) {
            Some(p) => self.read_phys(p, size),
            None => 0,
        }
    }

    fn write(&mut self, addr: u32, size: Size, value: u32) {
        if let Some(p) = self.phys(addr) {
            self.write_phys(p, size, value);
        }
    }

    fn read64(&mut self, addr: u32) -> u64 {
        let a = addr & !7;
        (self.read(a, Size::Word) as u64) << 32 | self.read(a.wrapping_add(4), Size::Word) as u64
    }

    fn write64(&mut self, addr: u32, value: u64) {
        let a = addr & !7;
        self.write(a, Size::Word, (value >> 32) as u32);
        self.write(a.wrapping_add(4), Size::Word, value as u32);
    }

    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        let arg = |i: usize| args.get(i).copied().unwrap_or(0);
        match func {
            isa::COP0_READ => self.cop0.read(arg(0), self.clock) as u32,
            isa::COP0_READ_HI => (self.cop0.read(arg(0), self.clock) >> 32) as u32,
            isa::COP0_WRITE => {
                let n = arg(0);
                let v = (arg(2) as u64) << 32 | arg(1) as u64;
                self.cop0.write(n, v, self.clock);
                match n {
                    isa::cop0::STATUS => {
                        self.fpu.fr = self.cop0.status() & status::FR != 0;
                        self.replan = true;
                    }
                    isa::cop0::COUNT | isa::cop0::COMPARE => self.plan_timer(),
                    isa::cop0::CAUSE => self.replan = true,
                    _ => {}
                }
                0
            }
            isa::TLB => {
                self.cop0.tlb_command(arg(0), self.clock);
                0
            }
            isa::EXCEPTION => self.cop0.exception(arg(0), arg(1), false),
            isa::ERET => {
                self.replan = true;
                self.cop0.eret()
            }
            isa::FPU_OP => {
                self.fpu.op(arg(0));
                0
            }
            isa::FPU_READ => self.fpu.read32(arg(0)),
            isa::FPU_READ_HI => (self.fpu.read64(arg(0)) >> 32) as u32,
            isa::FPU_WRITE => {
                self.fpu.write32(arg(0), arg(1));
                0
            }
            isa::FPU_WRITE64 => {
                self.fpu
                    .write64(arg(0), (arg(2) as u64) << 32 | arg(1) as u64);
                0
            }
            isa::FPU_READ_CONTROL => self.fpu.read_control(arg(0)),
            isa::FPU_WRITE_CONTROL => {
                self.fpu.write_control(arg(0), arg(1));
                0
            }
            isa::FPU_CONDITION => self.fpu.condition() as u32,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_boot_code_is_left_in_ram() {
        let mut rom: Vec<u8> = (0..0x1000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        rom[8..12].copy_from_slice(&0x8000_0400u32.to_be_bytes());
        let rom: &[u8] = rom.leak();
        let mut m = Machine::new(rom).unwrap();
        let word =
            |m: &Machine, at: usize| u32::from_be_bytes(m.rdram[at..at + 4].try_into().unwrap());
        m.cic = Cic::X103;
        m.boot();
        // The word Banjo-Kazooie reads.
        assert_eq!(m.rdram[0x1D8..0x1DC], rom[0x698..0x69C]);
        assert_eq!(word(&m, 0x310), 6103);
        // The 6105's reaches past the variables, which are written later.
        m.cic = Cic::X105;
        m.boot();
        assert_eq!(m.rdram[4..0x300], rom[0x554..0x850]);
        assert_eq!(word(&m, 0x310), 6105);
        assert_eq!(m.rdram[0x334..0x338], rom[0x884..0x888]);
    }

    #[test]
    fn narrow_stores_write_whole_words_outside_rdram() {
        let mut m = Machine::new(vec![0; 0x1000].leak()).unwrap();
        for base in [0xA400_0000, 0xA400_1FF0, 0xBFC0_07C0] {
            for (at, size, want) in [
                (0, Size::Word, 0x1234_56AA),
                (0, Size::Byte, 0xAA00_0000),
                (1, Size::Byte, 0x56AA_0000),
                (2, Size::Byte, 0x3456_AA00),
                (3, Size::Byte, 0x1234_56AA),
                (0, Size::Half, 0x56AA_0000),
                (2, Size::Half, 0x1234_56AA),
            ] {
                m.write(base, Size::Word, u32::MAX);
                m.write(base + at, size, 0x1234_56AA);
                assert_eq!(m.read(base, Size::Word), want, "{base:x} {at} {size:?}");
                assert_ne!(m.read(base + 4, Size::Word), want, "the next word");
            }
        }
        // RDRAM takes the bytes given.
        m.write(0xA000_0400, Size::Word, u32::MAX);
        m.write(0xA000_0401, Size::Byte, 0x1234_56AA);
        assert_eq!(m.read(0xA000_0400, Size::Word), 0xFFAA_FFFF);
    }

    #[test]
    fn an_interpreted_byte_store_puts_the_whole_register_on_the_bus() {
        use hoist_interp::{Registers, Scratch, execute};
        use hoist_ir::Isa;
        // sb r2, 0xf(r1): the MI's mask register, as compiled code does it.
        let code = 0xA022_000Fu32.to_be_bytes();
        let inst = isa::Vr4300.lift(0x8000_0000, &mut |a| code[a as usize & 3]);
        let mut m = Machine::new(vec![0; 0x1000].leak()).unwrap();
        let mut regs = Registers::new(isa::REGISTERS);
        regs.set(isa::gpr(1), 0xA430_0000);
        regs.set(isa::gpr(2), 0x1234_56AA);
        execute(&inst, &mut regs, &mut m, &mut Scratch::default());
        assert_eq!(m.mi_mask, 0x1F);
    }

    #[test]
    fn a_64_mib_cart_has_its_rom_where_the_isviewer_would_be() {
        for (size, there) in [(0x400_0000, true), (0x3FF_0000, false)] {
            let mut rom = vec![0; size];
            rom[size - 0x1_0000..].fill(0x5A);
            let mut m = Machine::new(rom.leak()).unwrap();
            let word = m.read(0xB3FF_0020, Size::Word);
            assert_eq!(word == 0x5A5A_5A5A, there, "{size:x}");
            m.write(0xB3FF_0020, Size::Word, 0x6869_0000);
            m.write(0xB3FF_0014, Size::Word, 2);
            assert_eq!(m.tty.is_empty(), there);
        }
    }

    /// A console whose cart is `code`'s, by the header.
    fn cart(code: &[u8; 4]) -> Machine {
        let mut rom = vec![0; 0x1000];
        rom[0x3B..0x3F].copy_from_slice(code);
        Machine::new(rom.leak()).unwrap()
    }

    /// A PI DMA of `len` bytes between RDRAM and domain 2, waited for.
    fn dma(m: &mut Machine, dram: u32, at: u32, len: u32, to_cart: bool) {
        m.write_phys(0x0460_0000, Size::Word, dram);
        m.write_phys(0x0460_0004, Size::Word, DOMAIN_2 + at);
        let start = if to_cart { 0x0460_0008 } else { 0x0460_000C };
        m.write_phys(start, Size::Word, len - 1);
        m.clock = m.pi.busy_until.unwrap();
        m.sync();
    }

    #[test]
    fn dma_saves_to_sram_and_loads_from_it() {
        let mut m = cart(b"CZLE");
        let data: Vec<u8> = (0..0x1000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        m.rdram[0x1000..0x2000].copy_from_slice(&data);
        dma(&mut m, 0x1000, 0x20, 0x1000, true);
        let save = m.save.as_mut().unwrap();
        assert_eq!(save.data[0x20..0x1020], data);
        assert!(save.dirty && save.data[..0x20].iter().all(|&b| b == 0xFF));
        dma(&mut m, 0x4000, 0x20, 0x1000, false);
        assert_eq!(m.rdram[0x4000..0x5000], data);
        // A word at a time, as the CPU does it.
        m.write(0xA800_0100, Size::Word, 0x1234_5678);
        assert_eq!(m.read(0xA800_0100, Size::Word), 0x1234_5678);
        // Past the end of RDRAM there is nothing to save.
        dma(&mut m, RDRAM_SIZE as u32 - 8, 0, 0x100, true);
        assert_eq!(m.save.as_ref().unwrap().data[0x20..0x28], data[..8]);
        // A transfer takes its domain's time.
        let quick = m.pi.cycles(DOMAIN_2, 0x1000);
        m.write_phys(0x0460_0028, Size::Word, 0xFF);
        assert!(m.pi.cycles(DOMAIN_2, 0x1000) > quick);
        assert_eq!(m.pi.cycles(0x1000_0000, 0x1000), quick);
    }

    #[test]
    fn dma_saves_to_flash_as_games_do() {
        const COMMAND: u32 = 0xA801_0000;
        let mut m = cart(b"NMQE");
        m.save.as_mut().unwrap().data.fill(0);
        let done = |m: &mut Machine| {
            while m.read(0xA800_0000, Size::Word) & 3 != 0 {
                m.clock += CPU_HZ / 1000;
            }
        };
        m.write(COMMAND, Size::Word, 0xE100_0000);
        dma(&mut m, 0x3000, 0, 8, false);
        assert_eq!(
            m.rdram[0x3000..0x3008],
            [0x11, 0x11, 0x80, 1, 0, 0xC2, 0, 0x1D]
        );
        m.write(COMMAND, Size::Word, 0x4B00_0080);
        m.write(COMMAND, Size::Word, 0x7800_0000);
        done(&mut m);
        let data: Vec<u8> = (0..0x100u32).map(|i| (i * 3) as u8).collect();
        m.rdram[0x1000..0x1100].copy_from_slice(&data);
        for page in 0..2 {
            m.write(COMMAND, Size::Word, 0xB400_0000);
            dma(&mut m, 0x1000 + page * 128, 0, 128, true);
            m.write(COMMAND, Size::Word, 0xA500_0080 + page);
            done(&mut m);
        }
        m.write(COMMAND, Size::Word, 0xF000_0000);
        dma(&mut m, 0x2000, 0x80 * 128, 0x100, false);
        assert_eq!(m.rdram[0x2000..0x2100], data);
        assert_eq!(m.save.unwrap().data[..0x4000], [0; 0x4000]);
    }

    #[test]
    fn a_cart_without_save_memory_leaves_the_address_on_the_bus() {
        let mut m = cart(b"NHOE");
        assert!(m.save.is_none());
        m.write(0xA800_1234, Size::Word, 1);
        assert_eq!(m.read(0xA800_1234, Size::Word), 0x1234_1234);
    }

    #[test]
    fn an_si_dma_past_the_end_of_rdram_reads_zeros_and_writes_nothing() {
        const DRAM_ADDR: u32 = 0x0480_0000;
        const FROM_PIF: u32 = 0x0480_0004;
        const TO_PIF: u32 = 0x0480_0010;
        const TOP: u32 = RDRAM_SIZE as u32;
        for at in [TOP - 64, TOP - 56, TOP - 8, TOP, 0x00FF_FFF8] {
            let mut m = Machine::new(vec![0; 0x1000].leak()).unwrap();
            // What of the 64 bytes is in RDRAM.
            let there = TOP.saturating_sub(at).min(64) as usize;
            m.rdram[RDRAM_SIZE - 64..].fill(4);
            m.write_phys(DRAM_ADDR, Size::Word, at);
            m.write_phys(TO_PIF, Size::Word, 0x1FC0_07C0);
            // The last byte is the PIF's command: 4 does nothing.
            let mut sent = [0; 63];
            sent[..there.min(63)].fill(4);
            assert_eq!(m.si.ram[..63], sent, "{at:X}h");
            m.si.ram = [9; 64];
            m.write_phys(FROM_PIF, Size::Word, 0x1FC0_07C0);
            assert!(m.rdram[RDRAM_SIZE - there..].iter().all(|&b| b == 9));
            let below = RDRAM_SIZE - 64..RDRAM_SIZE - there;
            assert!(m.rdram[below].iter().all(|&b| b == 4));
            assert!(m.si.busy_until.is_some(), "it still ends, and interrupts");
        }
    }

    /// The CPU sees what a running RSP has done by now in its memories, and
    /// what it writes there comes after that.
    #[test]
    fn the_rsps_memories_are_up_to_date() {
        let mut m = Machine::new(vec![0; 0x1000].leak()).unwrap();
        // loop: addiu r1,r1,1; sw r1,0(r0); j loop; sw r1,4(r0)
        for (i, w) in [0x2421_0001, 0xAC01_0000, 0x0800_0000, 0xAC01_0004]
            .into_iter()
            .enumerate()
        {
            m.write(0xA400_1000 + 4 * i as u32, Size::Word, w);
        }
        m.write(0xA408_0000, Size::Word, 0);
        m.write(0xA404_0010, Size::Word, 1); // let it run
        let mut last = 0;
        for _ in 0..3 {
            m.clock += 600;
            let count = m.read(0xA400_0000, Size::Word);
            assert!(count > last + 50, "{count} after {last}");
            last = count;
        }
        m.clock += 600;
        m.write(0xA400_0000, Size::Word, 0);
        assert!(m.sp.dmem[4..8] > last.to_be_bytes()[..]);
        assert_eq!(m.sp.dmem[..4], [0; 4]);
    }
}
