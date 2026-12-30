//! The console around the CPU: memory and what reaching it costs, the
//! registers, interrupts, and when everything else happens.
//!
//! The clock counts the CPU's cycles, and every use of the bus adds to it.
//! The other devices are caught up when it passes the moment one of them
//! has something to do ([`Machine::next`]), which each use of the bus
//! checks first; that is also where a DMA takes the bus. The CPU checks one
//! more moment, before each instruction: [`Machine::budget`], when the
//! dispatcher has to look at something, such as an interrupt.

use crate::apu::Apu;
use crate::cart::Cartridge;
use crate::dma::{Dma, Start};
use crate::ppu::{HEIGHT, LINE_CYCLES, LINES, Ppu};
use crate::rec::CodeWatch;
use crate::sio::Sio;
use crate::timers::Timers;
use hoist_interp::Bus;
use hoist_ir::Size;
use hoist_isa_arm7tdmi::{self as isa, THUMB};

pub const CPU_HZ: u32 = 1 << 24;

pub const BIOS_SIZE: usize = 0x4000;
pub const EWRAM_SIZE: usize = 0x4_0000;
pub const IWRAM_SIZE: usize = 0x8000;

/// Button names, in the order of the `KEYINPUT` register's bits.
pub const BUTTONS: [&str; 10] = [
    "a", "b", "select", "start", "right", "left", "up", "down", "r", "l",
];

/// Interrupts, as bits of `IE` and `IF`.
mod irq {
    pub const VBLANK: u16 = 1 << 0;
    pub const HBLANK: u16 = 1 << 1;
    pub const VCOUNT: u16 = 1 << 2;
    pub const TIMER: u16 = 1 << 3;
    pub const SERIAL: u16 = 1 << 7;
    pub const DMA: u16 = 1 << 8;
    pub const KEYPAD: u16 = 1 << 12;
    pub const CARTRIDGE: u16 = 1 << 13;
}

/// Cycles from an interrupt's flag until the CPU can see it. A write to the
/// interrupt registers takes one more to have its effect, and so does a
/// timer's overflow.
const IRQ_DELAY: u64 = 2;

/// Cycles the CPU takes to stop and go on again.
const HALT_EXIT: u64 = 2;

/// What happens on a line, by its cycle.
const LINE_EVENTS: [(u64, LineEvent); 7] = [
    (0, LineEvent::Start),
    (1, LineEvent::Match),
    (2, LineEvent::VBlankIrq),
    (3, LineEvent::MatchIrq),
    (16, LineEvent::Affine),
    (1007, LineEvent::HBlank),
    (1009, LineEvent::HBlankIrq),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineEvent {
    Start,
    Match,
    VBlankIrq,
    MatchIrq,
    Affine,
    HBlank,
    HBlankIrq,
}

/// Instructions read from the cartridge ahead of the CPU, while it leaves
/// the bus alone: up to eight halfwords. Worked out when the CPU asks.
#[derive(Debug, Default)]
struct Prefetch {
    on: bool,
    /// Reading, or full: what follows the last code read is in `head`.
    active: bool,
    /// The address of the next halfword the CPU has not had.
    head: u32,
    /// Halfwords waiting, and when the one being read arrives.
    count: u32,
    ready: u64,
    /// Cycles to read one.
    cost: u64,
}

impl Prefetch {
    const SIZE: u32 = 8;

    /// Read up to `now`.
    #[inline]
    fn run(&mut self, now: u64) {
        while self.count < Self::SIZE && self.ready <= now {
            self.count += 1;
            self.ready += self.cost;
        }
    }
}

/// Cycles of an access, by region, for halfwords (and bytes) and words.
#[derive(Debug, Clone, Copy)]
struct Costs {
    half: [u8; 16],
    word: [u8; 16],
}

pub struct Machine {
    pub clock: u64,
    /// The dispatcher has something to do once the clock gets here.
    pub budget: u64,
    /// A device has something to do once the clock gets here.
    next: u64,
    pub bios: Box<[u8; BIOS_SIZE]>,
    pub ewram: Box<[u8; EWRAM_SIZE]>,
    pub iwram: Box<[u8; IWRAM_SIZE]>,
    pub cart: Cartridge,
    pub ppu: Ppu,
    pub apu: Apu,
    timers: Timers,
    dma: Dma,
    /// Channel 3 captures this frame's picture.
    capturing: bool,
    sio: Sio,
    pub code: CodeWatch,
    /// How many instructions compiled code fetched when the budget ran out
    /// and left to the dispatcher to run.
    pub replay: u32,
    /// The version of a page of RAM's code that has the instruction asked
    /// for, though maybe not as the start of a block.
    pub variant: Option<u16>,
    /// Costs of accesses that start anew, and of those that follow on.
    first: Costs,
    follow: Costs,
    prefetch: Prefetch,
    /// The next instruction fetch follows on from the last access, and a
    /// word could: no DMA came between.
    follows: bool,
    unbroken: bool,
    /// Where the cartridge is in the ROM during a DMA: it is given the
    /// address of a transfer's first access, and counts on by itself.
    rom_at: Option<u32>,
    /// The last instruction fetched, two ahead of the one running, with
    /// [`THUMB`]. What it is stays on the bus.
    at: u32,
    /// The last instruction fetched from the BIOS, which is all that code
    /// elsewhere can read of it.
    bios_word: u32,
    /// The current line, the clock when it started, and its next event.
    line: u32,
    line_start: u64,
    line_event: usize,
    dispstat: u16,
    waitcnt: u16,
    /// The undocumented control of the larger RAM's speed.
    ram_control: u32,
    ie: u16,
    if_: u16,
    ime: bool,
    /// When the CPU starts and stops seeing an interrupt.
    irq_from: u64,
    irq_until: u64,
    /// When an interrupt's flag was last set.
    raised: u64,
    /// The CPU waits for an interrupt, and with everything else stopped.
    pub halted: bool,
    stopped: bool,
    postflg: bool,
    /// Buttons held, a bit each, and which make an interrupt.
    keys: u16,
    keycnt: u16,
    /// The picture is done: set at the start of the vertical blank.
    pub frame_done: bool,
}

impl Machine {
    pub fn new(bios: &[u8], cart: Cartridge) -> Machine {
        let mut b = Box::new([0; BIOS_SIZE]);
        let n = bios.len().min(BIOS_SIZE);
        b[..n].copy_from_slice(&bios[..n]);
        let costs = Costs {
            half: [1; 16],
            word: [1; 16],
        };
        let mut m = Machine {
            clock: 0,
            budget: 0,
            next: 0,
            bios: b,
            ewram: Box::new([0; EWRAM_SIZE]),
            iwram: Box::new([0; IWRAM_SIZE]),
            cart,
            ppu: Ppu::default(),
            apu: Apu::default(),
            timers: Timers::default(),
            dma: Dma::default(),
            capturing: false,
            sio: Sio::default(),
            code: CodeWatch::default(),
            replay: 0,
            variant: None,
            first: costs,
            follow: costs,
            prefetch: Prefetch::default(),
            follows: false,
            unbroken: true,
            rom_at: None,
            at: 0,
            bios_word: 0,
            line: 0,
            line_start: 0,
            line_event: 0,
            dispstat: 0,
            waitcnt: 0,
            ram_control: 0x0D00_0020,
            ie: 0,
            if_: 0,
            ime: false,
            irq_from: u64::MAX,
            irq_until: u64::MAX,
            raised: 0,
            halted: false,
            stopped: false,
            postflg: false,
            keys: 0,
            keycnt: 0,
            frame_done: false,
        };
        m.set_costs();
        m
    }

    // ---- Time ----

    fn set_costs(&mut self) {
        let w = self.waitcnt as usize;
        let ram = 16 - (self.ram_control >> 24 & 15) as u8;
        let mut first = [1u8, 1, ram, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut follow = first;
        const FIRST: [u8; 4] = [5, 4, 3, 9];
        for (i, slow) in [3, 5, 9].into_iter().enumerate() {
            let f = FIRST[w >> (2 + 3 * i) & 3];
            let s = if w >> (4 + 3 * i) & 1 != 0 { 2 } else { slow };
            first[8 + 2 * i..][..2].fill(f);
            follow[8 + 2 * i..][..2].fill(s);
        }
        first[14..].fill(FIRST[w & 3]);
        follow[14..].fill(FIRST[w & 3]);
        // A word takes two halfwords where the bus is that narrow. The
        // cartridge's RAM has a bus of bytes, and gives one.
        let word = |start: &[u8; 16]| {
            std::array::from_fn(|r| match r {
                2 | 5 | 6 | 8..=13 => start[r] + follow[r],
                _ => start[r],
            })
        };
        self.first = Costs {
            half: first,
            word: word(&first),
        };
        self.follow = Costs {
            half: follow,
            word: word(&follow),
        };
        self.prefetch.on = w & 0x4000 != 0;
    }

    /// What an access costs, and what it does to the prefetch.
    #[inline]
    fn cost(&mut self, addr: u32, word: bool, follows: bool) -> u64 {
        let region = (addr >> 24) as usize;
        if region >= 8 {
            return self.cart_cost(addr, word, follows);
        }
        let c = if word {
            self.first.word[region]
        } else {
            self.first.half[region]
        };
        c as u64
    }

    fn cart_cost(&mut self, addr: u32, word: bool, follows: bool) -> u64 {
        let region = (addr >> 24) as usize;
        if region >= 16 {
            return 1;
        }
        let mut extra = 0;
        if self.prefetch.active {
            // A halfword about to arrive is waited for.
            self.prefetch.run(self.clock);
            let p = &mut self.prefetch;
            p.active = false;
            if p.count < Prefetch::SIZE && p.ready == self.clock + 1 {
                extra = 1;
            }
        }
        // The cartridge has to be given the address again every 128 KiB.
        let costs = if follows && addr & 0x1_FFFF != 0 {
            &self.follow
        } else {
            &self.first
        };
        let c = if word {
            costs.word[region]
        } else {
            costs.half[region]
        };
        c as u64 + extra
    }

    /// Before each use of the bus.
    #[inline]
    fn begin(&mut self) {
        if self.clock >= self.next {
            self.catch_up();
        }
    }

    #[inline(never)]
    fn catch_up(&mut self) {
        self.run_due();
        // A DMA can stop the CPU in the middle of an instruction.
        self.wait_from(0);
    }

    /// Everything due happens, and DMAs run.
    fn run_due(&mut self) {
        self.run_devices();
        while let Some(i) = self.dma.ready(self.clock) {
            self.run_dma(i);
            self.run_devices();
        }
    }

    fn device_next(&self) -> u64 {
        (self.line_start + LINE_EVENTS[self.line_event].0)
            .min(self.timers.next())
            .min(self.sio.done)
    }

    fn plan(&mut self) {
        self.next = self.device_next().min(self.dma.next());
    }

    /// Run the devices up to the clock.
    fn run_devices(&mut self) {
        loop {
            let t = self.device_next();
            if t > self.clock {
                break;
            }
            if t == self.line_start + LINE_EVENTS[self.line_event].0 {
                self.line_event(t);
            } else if t == self.sio.done {
                if self.sio.finish() {
                    self.raise(irq::SERIAL, t);
                }
            } else {
                self.timer_event(t);
            }
        }
        self.plan();
    }

    fn timer_event(&mut self, t: u64) {
        let hit = self.timers.run(t);
        for i in (0..4).filter(|i| hit >> i & 1 != 0) {
            if self.timers.t[i].irq() {
                self.raise(irq::TIMER << i, t + 1);
            }
            if self.timers.sound >> i & 1 != 0 {
                let want = self.apu.timer(i, t);
                for f in (0..2).filter(|f| want >> f & 1 != 0) {
                    // Each channel serves the FIFO it writes to.
                    for c in 1..3 {
                        if self.dma.ch[c].dst == 0x0400_00A0 + 4 * f {
                            self.dma.trigger_one(c, Start::Special, t);
                        }
                    }
                }
            }
        }
    }

    fn line_event(&mut self, t: u64) {
        let (_, event) = LINE_EVENTS[self.line_event];
        self.line_event += 1;
        match event {
            LineEvent::Start => {
                self.dispstat &= !3;
                if (HEIGHT as u32..LINES - 1).contains(&self.line) {
                    self.dispstat |= 1;
                }
                self.ppu.start_line(self.line);
                if self.line == HEIGHT as u32 {
                    self.dma.trigger(Start::VBlank, t);
                    self.apu.run(t);
                    self.frame_done = true;
                    self.budget = 0;
                }
            }
            LineEvent::Match => self.match_line(),
            LineEvent::VBlankIrq => {
                if self.line == HEIGHT as u32 && self.dispstat & 8 != 0 {
                    self.raise(irq::VBLANK, t);
                }
            }
            LineEvent::MatchIrq => {
                if self.dispstat & 0x24 == 0x24 {
                    self.raise(irq::VCOUNT, t);
                }
                self.capture(t);
            }
            LineEvent::Affine => self.ppu.step_affine(self.line),
            LineEvent::HBlank => {
                self.dispstat |= 2;
                self.ppu.end_line(self.line);
                if self.line < HEIGHT as u32 {
                    self.dma.trigger(Start::HBlank, t);
                }
            }
            LineEvent::HBlankIrq => {
                if self.dispstat & 0x10 != 0 {
                    self.raise(irq::HBLANK, t);
                }
                self.line_event = 0;
                self.line_start += LINE_CYCLES;
                self.line = (self.line + 1) % LINES;
            }
        }
    }

    /// Video capture: from the third line on, a transfer a line, the last
    /// two lines late. A channel switched on later waits for the next frame.
    fn capture(&mut self, t: u64) {
        let c = &mut self.dma.ch[3];
        let on = c.on() && c.start() == Start::Special;
        match self.line {
            2 => self.capturing = on,
            162 if self.capturing && on => {
                self.capturing = false;
                c.control &= 0x7FFF;
            }
            _ => {}
        }
        if self.capturing {
            self.dma.trigger_one(3, Start::Special, t);
        }
    }

    fn match_line(&mut self) {
        self.dispstat &= !4;
        if self.line == (self.dispstat >> 8) as u32 {
            self.dispstat |= 4;
        }
    }

    /// The line `VCOUNT` shows: the next one is set up early.
    fn vcount(&self) -> u16 {
        if self.clock < self.line_start {
            ((self.line + LINES - 1) % LINES) as u16
        } else {
            self.line as u16
        }
    }

    // ---- Interrupts ----

    fn raise(&mut self, bits: u16, t: u64) {
        self.raised = t;
        self.if_ |= bits;
        self.update_irq(t);
    }

    /// `IE`, `IF` or `IME` changed at `t`.
    fn update_irq(&mut self, t: u64) {
        let line = self.ime && self.ie & self.if_ != 0;
        let seen = self.irq_from != u64::MAX && self.irq_until == u64::MAX;
        if line && !seen {
            self.irq_from = t + IRQ_DELAY;
            self.irq_until = u64::MAX;
            self.budget = self.budget.min(self.irq_from);
        } else if !line && seen {
            self.irq_until = t + IRQ_DELAY;
        }
    }

    /// Whether the CPU sees an interrupt now.
    pub fn irq_line(&self) -> bool {
        (self.irq_from..self.irq_until).contains(&self.clock)
    }

    /// The dispatcher is about to run code, having done what it had to:
    /// set when it is needed again.
    pub fn set_budget(&mut self) {
        self.budget = if self.irq_from > self.clock {
            self.irq_from
        } else {
            u64::MAX
        };
    }

    /// If the CPU is stopped, wait for an interrupt or the end of the frame.
    pub fn wait(&mut self) {
        // The CPU stops a cycle after its own write.
        self.wait_from(1);
    }

    fn wait_from(&mut self, ran: u64) {
        while self.halted && !self.frame_done {
            let wakes = if self.stopped {
                irq::SERIAL | irq::KEYPAD | irq::CARTRIDGE
            } else {
                !0
            };
            if self.ie & self.if_ & wakes != 0 {
                self.halted = false;
                self.stopped = false;
                self.clock += HALT_EXIT;
                return;
            }
            self.clock = self.clock.max(self.next);
            self.run_due();
            if self.ie & self.if_ & wakes != 0 {
                self.clock = self.clock.max(self.raised + 1 - ran);
            }
        }
    }

    /// The buttons held, for [`Machine::set_buttons`].
    pub fn buttons(&self) -> u32 {
        self.keys as u32
    }

    pub fn set_buttons(&mut self, mask: u32) {
        self.keys = mask as u16 & 0x3FF;
        self.check_keys();
    }

    fn check_keys(&mut self) {
        let picked = self.keycnt & 0x3FF;
        let hit = if self.keycnt & 0x8000 != 0 {
            self.keys & picked == picked
        } else {
            self.keys & picked != 0
        };
        if self.keycnt & 0x4000 != 0 && hit {
            self.raise(irq::KEYPAD, self.clock);
        }
    }

    // ---- DMA ----

    /// Channel `i` moves a unit.
    fn run_dma(&mut self, i: usize) {
        let mut c = self.dma.ch[i];
        let sound = self.dma.is_sound(i);
        // A FIFO takes words, whatever the control register says.
        let size = if c.words() || sound {
            Size::Word
        } else {
            Size::Half
        };
        let first = !c.moving;
        if first {
            c.moving = true;
            self.clock += 1;
            self.rom_at = None;
            if i == 3 && (self.cart.is_eeprom(c.dst) || self.cart.is_eeprom(c.src)) {
                self.cart.eeprom_transfer(c.left);
            }
        }
        let at = self.dma_access(c.src, size, !first);
        // Below the RAM it reads nothing, and gives what it last read.
        if c.src >= 0x0200_0000 {
            let v = self.bus_read(at, size);
            c.latch = if size == Size::Word {
                v
            } else {
                v & 0xFFFF | v << 16
            };
        }
        let at = self.dma_access(c.dst, size, !first);
        let v = c.latch >> if size == Size::Half { 8 * (at & 2) } else { 0 };
        c.src = c.src.wrapping_add_signed(c.src_step(size));
        if !sound {
            c.dst = c.dst.wrapping_add_signed(c.dst_step(size));
        }
        c.left -= 1;
        self.dma.ch[i] = c;
        // This can write the channel's own registers.
        self.bus_write(at, size, v);
        if c.left == 0 {
            self.clock += 1;
            self.dma.finish(i);
            if c.irq() {
                self.raise(irq::DMA << i, self.clock);
            }
        }
        self.follows = false;
        self.unbroken = false;
    }

    /// An access of a DMA takes its time. Returns the address the memory sees.
    fn dma_access(&mut self, addr: u32, size: Size, follows: bool) -> u32 {
        let word = size == Size::Word;
        let (at, follows) = if !(8..14).contains(&(addr >> 24)) {
            (addr, follows)
        } else {
            let next = self.rom_at.unwrap_or(addr);
            (next, self.rom_at.replace(next + size.bytes()).is_some())
        };
        self.clock += self.cost(at, word, follows);
        self.run_devices();
        at
    }

    // ---- The CPU's side of the bus ----

    /// Fetch the instruction at `pc` (with [`THUMB`]).
    #[inline]
    pub fn fetch(&mut self, pc: u32) {
        self.begin();
        self.fetch_one(pc, self.follows);
        self.follows = true;
    }

    /// [`Machine::fetch`] where every access takes a cycle: the BIOS and the
    /// smaller RAM.
    #[inline]
    pub fn fetch_near(&mut self, pc: u32) {
        self.begin();
        self.at = pc;
        self.clock += 1;
        self.follows = true;
    }

    #[inline]
    fn fetch_one(&mut self, pc: u32, follows: bool) {
        self.at = pc;
        match pc >> 24 {
            0 | 3 => self.clock += 1,
            8..=13 => self.fetch_rom(pc, follows),
            _ => self.clock += self.cost(pc & !1, pc & THUMB == 0, follows),
        }
    }

    #[inline(never)]
    fn fetch_rom(&mut self, pc: u32, follows: bool) {
        let word = pc & THUMB == 0;
        let addr = pc & if word { !3 } else { !1 };
        let need = if word { 2 } else { 1 };
        if self.prefetch.active && self.prefetch.head == addr {
            let p = &mut self.prefetch;
            p.run(self.clock);
            p.head += need * 2;
            if p.count >= need {
                if p.count == Prefetch::SIZE {
                    p.ready = self.clock + p.cost;
                }
                p.count -= need;
                self.clock += 1;
            } else {
                let last = p.ready + (need - p.count - 1) as u64 * p.cost;
                p.count = 0;
                p.ready = last + p.cost;
                self.clock = last;
            }
            return;
        }
        self.clock += self.cart_cost(addr, word, follows);
        if self.prefetch.on {
            self.prefetch.active = true;
            self.prefetch.head = addr + need * 2;
            self.prefetch.count = 0;
            self.prefetch.cost = self.follow.half[(pc >> 24) as usize] as u64;
            self.prefetch.ready = self.clock + self.prefetch.cost;
        }
    }

    /// A jump to `pc`: fetch the two instructions there.
    #[inline(never)]
    pub fn refill(&mut self, pc: u32) {
        if self.at < BIOS_SIZE as u32 && pc >= BIOS_SIZE as u32 {
            self.bios_word = self.bios32(self.at);
        }
        self.begin();
        self.follows = true;
        self.fetch_one(pc, false);
        self.begin();
        let next = pc.wrapping_add(if pc & THUMB != 0 { 2 } else { 4 });
        self.fetch_one(next, self.follows);
        self.follows = true;
    }

    /// `n` cycles without the bus.
    #[inline]
    pub fn idle(&mut self, n: u32) {
        self.begin();
        self.clock += n as u64;
        self.follows = false;
    }

    #[inline]
    pub fn load(&mut self, addr: u32, size: Size, follows: bool) -> u32 {
        self.unbroken = true;
        self.begin();
        self.follows = false;
        let word = size == Size::Word;
        self.clock += self.cost(addr, word, follows && self.unbroken);
        match addr >> 24 {
            2 => read_ram(&self.ewram[..], addr, size),
            3 => read_ram(&self.iwram[..], addr, size),
            _ => {
                if addr >> 24 == 4 {
                    self.run_devices();
                }
                self.bus_read(addr, size)
            }
        }
    }

    #[inline]
    pub fn store(&mut self, addr: u32, size: Size, v: u32, follows: bool) {
        self.unbroken = true;
        self.begin();
        self.follows = false;
        let word = size == Size::Word;
        self.clock += self.cost(addr, word, follows && self.unbroken);
        if addr >> 24 == 4 {
            self.run_devices();
        }
        self.bus_write(addr, size, v);
    }

    // ---- Memory ----

    fn bios32(&self, addr: u32) -> u32 {
        read_ram(&self.bios[..], addr, Size::Word)
    }

    /// What is on the bus when nothing answers: the last instruction
    /// fetched, and in Thumb code whatever fills the other half.
    fn open_bus(&self) -> u32 {
        let at = self.at & !1;
        if self.at & THUMB == 0 {
            return self.peek32(at);
        }
        let last = self.peek16(at);
        match at >> 24 {
            // The BIOS and the sprites' attributes are read a word at a time.
            0 | 7 => self.peek32(at & !3),
            // The smaller RAM keeps the half that was not read.
            3 => {
                let other = self.peek16(at.wrapping_sub(2));
                if at & 2 == 0 {
                    last | other << 16
                } else {
                    other | last << 16
                }
            }
            _ => last | last << 16,
        }
    }

    /// Memory as code sees it: no side effects, and nothing protected.
    #[inline]
    pub fn peek(&self, addr: u32) -> u8 {
        (self.peek16(addr) >> (8 * (addr & 1))) as u8
    }

    #[inline]
    pub fn peek16(&self, addr: u32) -> u32 {
        match addr >> 24 {
            0 if addr < BIOS_SIZE as u32 => read_ram(&self.bios[..], addr, Size::Half),
            2 => read_ram(&self.ewram[..], addr, Size::Half),
            3 => read_ram(&self.iwram[..], addr, Size::Half),
            5 => read_ram(&self.ppu.palette[..], addr, Size::Half),
            6 => match self.ppu.vram_at(addr) {
                Some(a) => read_ram_at(&self.ppu.vram[..], a & !1, Size::Half),
                None => 0,
            },
            7 => read_ram(&self.ppu.oam[..], addr, Size::Half),
            8..=13 => self.cart.rom16(addr) as u32,
            14 | 15 => self.cart.read_save(addr) as u32 * 0x101,
            _ => 0,
        }
    }

    pub fn peek32(&self, addr: u32) -> u32 {
        self.peek16(addr & !3) | self.peek16(addr & !3 | 2) << 16
    }

    /// Read from anywhere. The address need not be a multiple of the size:
    /// the low bits are ignored, but for the byte-wide cartridge RAM.
    #[inline(never)]
    fn bus_read(&mut self, addr: u32, size: Size) -> u32 {
        match addr >> 24 {
            0 if addr < BIOS_SIZE as u32 => {
                let word = if self.at < BIOS_SIZE as u32 {
                    self.bios32(addr)
                } else {
                    self.bios_word
                };
                part(word, addr, size)
            }
            2 => read_ram(&self.ewram[..], addr, size),
            3 => read_ram(&self.iwram[..], addr, size),
            4 => match size {
                Size::Word => self.io_read(addr & !3) | self.io_read(addr & !3 | 2) << 16,
                Size::Half => self.io_read(addr & !1),
                _ => self.io_read(addr & !1) >> (8 * (addr & 1)) & 0xFF,
            },
            5 => read_ram(&self.ppu.palette[..], addr, size),
            6 => match self.ppu.vram_at(addr) {
                Some(a) => read_ram_at(&self.ppu.vram[..], a, size),
                None => 0,
            },
            7 => read_ram(&self.ppu.oam[..], addr, size),
            8..=13 if self.cart.special(addr) => match size {
                Size::Word => {
                    let lo = self.cart.read_special(addr & !3) as u32;
                    lo | (self.cart.read_special(addr & !3 | 2) as u32) << 16
                }
                Size::Half => self.cart.read_special(addr & !1) as u32,
                _ => (self.cart.read_special(addr & !1) >> (8 * (addr & 1))) as u32 & 0xFF,
            },
            8..=13 => part(self.cart.rom32(addr), addr, size),
            14 | 15 => {
                let v = self.cart.read_save(addr) as u32;
                match size {
                    Size::Word => v * 0x0101_0101,
                    Size::Half => v * 0x101,
                    _ => v,
                }
            }
            _ => part(self.open_bus(), addr, size),
        }
    }

    #[inline(never)]
    fn bus_write(&mut self, addr: u32, size: Size, v: u32) {
        match addr >> 24 {
            2 => {
                let a = addr as usize & (EWRAM_SIZE - 1);
                if self.code.wrote_ewram(a, size) {
                    self.budget = 0;
                }
                write_ram(&mut self.ewram[..], a, size, v);
            }
            3 => {
                let a = addr as usize & (IWRAM_SIZE - 1);
                if self.code.wrote_iwram(a, size) {
                    self.budget = 0;
                }
                write_ram(&mut self.iwram[..], a, size, v);
            }
            4 => {
                match size {
                    Size::Word => {
                        self.io_write(addr & !3, v as u16, 0xFFFF);
                        self.io_write(addr & !3 | 2, (v >> 16) as u16, 0xFFFF);
                    }
                    Size::Half => self.io_write(addr & !1, v as u16, 0xFFFF),
                    _ => {
                        let shift = 8 * (addr & 1);
                        self.io_write(addr & !1, (v as u16 & 0xFF) << shift, 0xFF << shift);
                    }
                }
                self.plan();
            }
            // A byte fills both halves of a halfword.
            5 => {
                let a = addr as usize & 0x3FF;
                match size {
                    Size::Byte => write_ram(&mut self.ppu.palette[..], a, Size::Half, v * 0x101),
                    _ => write_ram(&mut self.ppu.palette[..], a, size, v),
                }
            }
            6 => {
                let Some(a) = self.ppu.vram_at(addr) else {
                    return;
                };
                if size != Size::Byte {
                    write_ram(&mut self.ppu.vram[..], a, size, v);
                } else if self.ppu.takes_bytes(a) {
                    write_ram(&mut self.ppu.vram[..], a, Size::Half, (v & 0xFF) * 0x101);
                }
            }
            7 if size != Size::Byte => {
                write_ram(&mut self.ppu.oam[..], addr as usize & 0x3FF, size, v);
            }
            8..=13 => match size {
                Size::Word => {
                    self.cart.write_rom(addr & !3, v as u16);
                    self.cart.write_rom(addr & !3 | 2, (v >> 16) as u16);
                }
                _ => self.cart.write_rom(addr & !1, v as u16),
            },
            14 | 15 => {
                // Its bus takes the byte that would be at the address.
                let byte = match size {
                    Size::Word => v >> (8 * (addr & 3)),
                    Size::Half => v >> (8 * (addr & 1)),
                    _ => v,
                };
                self.cart.write_save(addr, byte as u8);
            }
            _ => {}
        }
    }

    // ---- Registers ----

    /// Read the halfword register at `addr`.
    fn io_read(&mut self, addr: u32) -> u32 {
        // The one register past the rest repeats every 64 KiB.
        match addr & 0xFFFF {
            0x800 => return self.ram_control & 0xFFFF,
            0x802 => return self.ram_control >> 16,
            _ => {}
        }
        let now = self.clock;
        let v = match addr & 0xFF_FFFF {
            0x004 => Some(self.dispstat),
            0x006 => Some(self.vcount()),
            a @ 0x000..=0x05E => self.ppu.read(a as usize),
            a @ 0x060..=0x09E => self.apu.read(a, now),
            0x0B8 | 0x0C4 | 0x0D0 | 0x0DC => Some(0),
            0x0BA => Some(self.dma.ch[0].control),
            0x0C6 => Some(self.dma.ch[1].control),
            0x0D2 => Some(self.dma.ch[2].control),
            0x0DE => Some(self.dma.ch[3].control),
            a @ 0x100..=0x10E => Some(self.timers.read(a, now)),
            0x130 => Some(!self.keys & 0x3FF),
            0x132 => Some(self.keycnt),
            a @ 0x120..=0x15E => self.sio.read(a),
            0x200 => Some(self.ie),
            0x202 => Some(self.if_),
            0x204 => Some(self.waitcnt),
            0x208 => Some(self.ime as u16),
            0x300 => Some(self.postflg as u16),
            0x206 | 0x20A | 0x302 => Some(0),
            _ => None,
        };
        match v {
            Some(v) => v as u32,
            None => self.open_bus() >> (8 * (addr & 2)) & 0xFFFF,
        }
    }

    /// Write the bits `mask` of the halfword register at `addr`.
    fn io_write(&mut self, addr: u32, v: u16, mask: u16) {
        let now = self.clock;
        let merge = |old: u16| old & !mask | v & mask;
        match addr & 0xFF_FFFF {
            0x004 => {
                let v = merge(self.dispstat);
                self.dispstat = self.dispstat & 7 | v & 0xFF38;
                let before = self.dispstat & 4;
                self.match_line();
                if self.dispstat & 0x24 == 0x24 && before == 0 {
                    self.raise(irq::VCOUNT, now);
                }
            }
            0x006 => {}
            a @ 0x000..=0x05E => {
                let v = merge(self.ppu.written(a as usize));
                self.ppu.write(a as usize, v);
            }
            a @ 0x060..=0x09E => {
                for i in (0..2).filter(|i| mask >> (8 * i) & 1 != 0) {
                    self.apu.write(a + i, (v >> (8 * i)) as u8, now);
                }
                self.timers.feed(self.apu.timers(), now);
            }
            a @ 0x0A0..=0x0A6 => {
                self.apu.run(now);
                let i = (a - 0xA0) as usize / 4;
                let b = v.to_le_bytes();
                match mask {
                    0xFFFF => self.apu.write_fifo(i, &b),
                    0xFF => self.apu.write_fifo(i, &b[..1]),
                    _ => self.apu.write_fifo(i, &b[1..]),
                }
            }
            a @ 0x0B0..=0x0DE => {
                let reg = a - 0xB0;
                let c = &self.dma.ch[(reg / 12) as usize];
                let old = match reg % 12 {
                    0 => c.sad as u16,
                    2 => (c.sad >> 16) as u16,
                    4 => c.dad as u16,
                    6 => (c.dad >> 16) as u16,
                    8 => c.count,
                    _ => c.control,
                };
                self.dma.write(reg, merge(old), now);
            }
            a @ 0x100..=0x10E => {
                let old = if a & 2 != 0 || mask == 0xFFFF {
                    self.timers.read(a, now)
                } else {
                    self.timers.reload(a)
                };
                self.timers.write(a, merge(old), now);
            }
            0x130 => {}
            0x132 => {
                self.keycnt = merge(self.keycnt) & 0xC3FF;
                self.check_keys();
            }
            a @ 0x120..=0x15E => {
                let old = self.sio.read(a).unwrap_or(0);
                self.sio.write(a, merge(old), now);
            }
            0x200 => {
                self.ie = merge(self.ie) & 0x3FFF;
                self.update_irq(now + 1);
            }
            0x202 => {
                self.if_ &= !(v & mask);
                self.update_irq(now + 1);
            }
            0x204 => {
                self.waitcnt = merge(self.waitcnt) & 0x5FFF;
                self.set_costs();
            }
            0x208 => {
                self.ime = merge(self.ime as u16) & 1 != 0;
                self.update_irq(now + 1);
            }
            0x300 => {
                // Only the BIOS reaches these two.
                if self.at >= BIOS_SIZE as u32 {
                    return;
                }
                if mask & 0xFF != 0 {
                    self.postflg |= v & 1 != 0;
                }
                if mask & 0xFF00 != 0 {
                    self.halted = true;
                    self.stopped = v & 0x8000 != 0;
                    self.budget = 0;
                }
            }
            a if a & 0xFFFC == 0x800 => {
                let shift = 8 * (a & 2);
                let old = (self.ram_control >> shift) as u16;
                self.ram_control =
                    self.ram_control & !(0xFFFF << shift) | (merge(old) as u32) << shift;
                self.set_costs();
            }
            _ => {}
        }
    }
}

/// The `size` bytes at `addr` within the word there.
#[inline]
fn part(word: u32, addr: u32, size: Size) -> u32 {
    match size {
        Size::Word => word,
        Size::Half => word >> (8 * (addr & 2)) & 0xFFFF,
        _ => word >> (8 * (addr & 3)) & 0xFF,
    }
}

/// Read RAM that repeats, whose size is a power of two.
#[inline]
fn read_ram(ram: &[u8], addr: u32, size: Size) -> u32 {
    read_ram_at(ram, addr as usize & (ram.len() - 1), size)
}

#[inline]
fn read_ram_at(ram: &[u8], at: usize, size: Size) -> u32 {
    match size {
        Size::Word => {
            let b = &ram[at & !3..][..4];
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        }
        Size::Half => {
            let b = &ram[at & !1..][..2];
            u16::from_le_bytes([b[0], b[1]]) as u32
        }
        _ => ram[at] as u32,
    }
}

#[inline]
fn write_ram(ram: &mut [u8], at: usize, size: Size, v: u32) {
    match size {
        Size::Word => ram[at & !3..][..4].copy_from_slice(&v.to_le_bytes()),
        Size::Half => ram[at & !1..][..2].copy_from_slice(&(v as u16).to_le_bytes()),
        _ => ram[at] = v as u8,
    }
}

impl Bus for Machine {
    fn read8(&mut self, addr: u32) -> u8 {
        self.load(addr, Size::Byte, false) as u8
    }
    fn write8(&mut self, addr: u32, value: u8) {
        self.store(addr, Size::Byte, value as u32, false);
    }
    fn read(&mut self, addr: u32, size: Size) -> u32 {
        self.load(addr, size, false)
    }
    fn write(&mut self, addr: u32, size: Size, value: u32) {
        self.store(addr, size, value, false);
    }
    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        match (func, args) {
            (isa::FETCH, &[pc]) => self.fetch(pc),
            (isa::REFILL, &[pc]) => self.refill(pc),
            (isa::IDLE, &[n]) => self.idle(n),
            (isa::LOAD_NEXT, &[addr]) => return self.load(addr, Size::Word, true),
            (isa::STORE_NEXT, &[addr, v]) => self.store(addr, Size::Word, v, true),
            _ => unreachable!("no bus function {func} of {} values", args.len()),
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_transfers_move_words() {
        let mut m = Machine::new(&[], Cartridge::new(&[0; 0x200]));
        // From EWRAM to FIFO A, repeating, when it asks, without the bit for
        // words, up and down.
        for (down, last) in [(0, 0x0200_0110), (1, 0x0200_00F0)] {
            m.bus_write(0x0400_00C4, Size::Word, 0);
            m.bus_write(0x0400_00BC, Size::Word, 0x0200_0100);
            m.bus_write(0x0400_00C0, Size::Word, 0x0400_00A0);
            m.bus_write(0x0400_00C4, Size::Word, (0xB200 | down << 7) << 16);
            for _ in 0..4 {
                m.run_dma(1);
            }
            assert_eq!(m.dma.ch[1].src, last);
        }
    }
}
