//! The sound unit: 24 voices playing ADPCM samples from 512 KiB of sound
//! RAM, with envelopes, pitch modulation, noise and reverb, mixed with the
//! drive's audio at 44.1 kHz.
//!
//! Samples are made lazily, when the SPU is touched or a frame ends. Only
//! while its interrupt is enabled does it need a look at every sample.
//! Within a sample the voices have their turns one after the other, then the
//! reverb, and each takes its registers then, so a sample can be left half
//! made (nugget's tests/spu/voice-turns, reverb-turns and pitch-write).
//! Voices interpolate between their last four samples with the hardware's
//! table, and ADSR envelopes and volume sweeps step as the hardware's
//! envelope unit does (psx-spx).

use std::collections::VecDeque;

/// CPU cycles per sample.
pub const CYCLES_PER_SAMPLE: u64 = 768;
pub const SAMPLE_RATE: u32 = 44_100;
/// CPU cycles per voice's turn, which the rest of a sample is counted in too.
const TURN: u64 = 24;
const VOICES: usize = 24;
/// The turn after the last voice's: mute, and the drive's audio.
const MIX: usize = VOICES;
/// When the reverb takes each of its registers. Its work is done in the last
/// of these turns. Measured for half of them, the rest go with those.
#[rustfmt::skip]
const REVERB_TURNS: [usize; 32] = [
    // dAPF1, dAPF2, vIIR, vCOMB1 to 4, vWALL, vAPF1, vAPF2.
    28, 29, 26, 27, 27, 28, 28, 26, 29, 29,
    // mSAME, mCOMB1, mCOMB2, dSAME and mDIFF, each left and right.
    26, 26, 27, 27, 27, 27, 25, 25, 27, 27,
    // mCOMB3, mCOMB4, dDIFF, mAPF1, mAPF2, and the input's volumes.
    28, 28, 28, 28, 26, 26, 29, 29, 29, 29, 26, 26,
];
const REVERB: usize = 29;
/// The last turn: main volume. An interrupt from any turn is raised in it.
const OUTPUT: usize = 30;
const RAM: usize = 512 * 1024;
/// Samples from when a key-on is seen to the attack's first step. In the
/// first the old note reads for the last time, already silent, and in the next
/// three the new one reads its first header.
const START: u32 = 5;
/// ADPCM is read a halfword at a time, which is four samples, and a block has
/// seven of them after its header.
const GROUP: usize = 4;
const GROUPS: u32 = 7;
/// What the count of samples starts from. Where it is against the capture
/// buffers' position changes each time a console is switched on; this is as
/// one was (nugget's tests/spu/spu).
const CLOCK: u32 = 78;
/// Halfwords the transfer FIFO holds.
const FIFO: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Phase {
    Attack,
    Decay,
    Sustain,
    Release,
    #[default]
    Off,
}

/// How an envelope moves: an ADSR phase's, or a volume sweep's.
#[derive(Clone, Copy, Default)]
struct Rate {
    shift: u32,
    step: u32,
    decreasing: bool,
    exponential: bool,
    /// Towards -8000h, not +7FFFh (a sweep's negative phase).
    negative: bool,
    /// Every rate bit set: the level never moves.
    never: bool,
}

impl Rate {
    /// One sample of the envelope unit, on `level`. All that have the same
    /// rate step in the same samples, by `clock`, which counts them (psx-spx,
    /// "Envelope Operation", and nugget's tests/spu/sweep-steps, key-timing
    /// and envx-write).
    fn tick(self, level: &mut i32, clock: u32) {
        let falls_from = if self.negative { -*level } else { *level };
        if self.decreasing && !(self.negative && self.exponential) && falls_from <= 0 {
            // At its end, or a sample ago past it.
            *level = 0;
            return;
        }
        if self.never {
            return;
        }
        let mut shift = self.shift;
        if self.exponential && !self.decreasing && !(-0x6000..0x6000).contains(level) {
            // A rise is slower from here on, but the two slowest wrap.
            shift += 2;
            if shift > 31 {
                shift -= 16;
            }
        }
        // Nothing is slower than a step every 8000h samples.
        let every = 1 << (shift.clamp(11, 26) - 11);
        if clock & (every - 1) != every / 2 {
            return;
        }
        let mut step = 7 - self.step as i32;
        if self.decreasing != self.negative || self.decreasing && self.exponential {
            step = !step;
        }
        step <<= 11u32.saturating_sub(shift);
        if self.exponential && self.decreasing {
            step = (step * *level) >> 15;
        }
        *level = (*level + step).clamp(-0x8000, 0x7FFF);
    }
}

/// A volume register: fixed, or sweeping from where it is.
#[derive(Clone, Copy, Default)]
struct Volume {
    reg: u16,
    level: i32,
}

impl Volume {
    /// The level for the next sample, once this one has been played. A fixed
    /// one is taken then too, so a sweep written right after it starts from
    /// the one before.
    fn tick(&mut self, clock: u32) {
        let v = self.reg;
        if v & 0x8000 == 0 {
            self.level = (v << 1) as i16 as i32;
            return;
        }
        Rate {
            shift: (v as u32 >> 2) & 0x1F,
            step: v as u32 & 3,
            decreasing: v & (1 << 13) != 0,
            exponential: v & (1 << 14) != 0,
            negative: v & (1 << 12) != 0,
            never: v & 0x7F == 0x7F,
        }
        .tick(&mut self.level, clock);
    }
}

#[derive(Clone, Copy, Default)]
struct Voice {
    vol: [Volume; 2],
    pitch: u16,
    start: u32,
    repeat: u32,
    /// The repeat address was written by the CPU since key-on: loop-start flags leave it.
    repeat_written: bool,
    adsr: u32,
    level: i32,
    phase: Phase,
    /// Samples until the attack starts, after a key-on.
    starting: u32,
    /// The block it is reading, and how many of its groups it has read.
    block: u32,
    groups: u32,
    /// It came into the block in the middle: the halfword there is the header
    /// for the next group.
    middle: bool,
    /// The last samples read. The filters take theirs from here, and a key-on
    /// starts at its beginning again without clearing it.
    ring: [i16; 3 * GROUP],
    /// Where the next group goes, and how many samples before that are still
    /// to be played.
    next: usize,
    left: usize,
    /// The four samples it plays between, oldest first, and how far.
    window: [i16; 4],
    counter: u32,
    /// What it read in this sample shows in the next: an end block, and the
    /// interrupt's address.
    ended: bool,
    hit: bool,
    /// Output before volume, for pitch modulation of the next voice.
    out: i32,
}

impl Voice {
    /// A sample of a key-on, before the attack.
    fn start(&mut self, ram: &[u8], watched: Option<u32>) {
        match self.starting {
            // A new start address still counts in these two.
            4 | 3 => {
                if self.starting == 4 {
                    // The filters go on from the samples at the ring's end,
                    // whatever they are (nugget's tests/spu/keyon-decode).
                    self.next = 0;
                    self.left = 0;
                    self.counter = 0;
                    self.phase = Phase::Attack;
                    self.repeat_written = false;
                    self.ended = false;
                }
                self.block = self.start;
                self.hit |= watched == Some(self.start);
                self.take_loop_start(ram, self.start);
            }
            2 => {
                self.enter(ram, self.block);
                self.read(ram, watched);
                self.read(ram, watched);
                self.window.copy_from_slice(&self.ring[..GROUP]);
                self.left -= GROUP;
            }
            _ => {
                self.read(ram, watched);
            }
        }
    }

    /// Go to the block at `at`, or to the middle of one: then it leaves out
    /// the first half, and the halfword after that is the first header
    /// (nugget's tests/spu/mid-block).
    fn enter(&mut self, ram: &[u8], at: u32) {
        self.take_loop_start(ram, at);
        self.block = at & !0xF;
        self.middle = at != self.block;
        self.groups = if self.middle { 4 } else { 0 };
    }

    /// Follow the loop-start flag of the header at `at`.
    fn take_loop_start(&mut self, ram: &[u8], at: u32) {
        if ram[at as usize + 1] & 4 != 0 && !self.repeat_written {
            self.repeat = at & !0xF;
        }
    }

    /// Read on, once a sample: another group, if no more than one is left to
    /// play. The header is read in every sample, and followed as it is then
    /// (nugget's tests/spu/read-ahead). Notes whether it read the `watched`
    /// address. Returns whether the sample ends here.
    fn read(&mut self, ram: &[u8], watched: Option<u32>) -> bool {
        self.take_loop_start(ram, self.block);
        let mut jumped = false;
        if self.left <= GROUP {
            if self.groups == GROUPS {
                let next = match ram[self.block as usize + 1] & 1 {
                    0 => (self.block + 16) & (RAM as u32 - 1),
                    _ => self.repeat,
                };
                self.enter(ram, next);
                jumped = self.middle;
            }
            self.decode(ram);
            self.ended |= self.groups == GROUPS && ram[self.block as usize + 1] & 1 != 0;
        }
        if let Some(watched) = watched {
            // In a sample that jumps to the middle, that is the only header.
            self.hit |= watched == self.block && !jumped
                || watched == self.block + 8 && (jumped || self.groups == 4);
        }
        self.groups == GROUPS && ram[self.block as usize + 1] & 3 == 1
    }

    /// Decode the block's next group.
    fn decode(&mut self, ram: &[u8]) {
        // The filters from 5 on keep nothing of the samples before.
        const POS: [i32; 6] = [0, 60, 115, 98, 122, 0];
        const NEG: [i32; 6] = [0, 0, -52, -55, -60, 0];
        let block = self.block as usize;
        let header = ram[block + std::mem::take(&mut self.middle) as usize * 8];
        let shift = header & 0xF;
        let filter = (header >> 4).min(5) as usize;
        let at = block + 2 + self.groups as usize * 2;
        let group = u16::from_le_bytes([ram[at], ram[at + 1]]);
        let last = self.ring.len() - 1;
        let mut old = self.ring[self.next.checked_sub(1).unwrap_or(last)] as i32;
        let mut older = self.ring[self.next.checked_sub(2).unwrap_or(last - 1)] as i32;
        for i in 0..GROUP {
            let raw = match (((group >> (i * 4)) << 12) as i16, shift) {
                (v, 0..=12) => (v >> shift) as i32,
                (v, _) => (v >> 15) as i32 * 128,
            };
            // Each term keeps one bit below the result.
            let kept = ((old * POS[filter]) >> 5) + ((older * NEG[filter]) >> 5);
            let s = clamp16(raw + (kept >> 1));
            older = old;
            old = s as i32;
            self.ring[self.next + i] = s;
        }
        self.next = (self.next + GROUP) % self.ring.len();
        self.left += GROUP;
        self.groups += 1;
    }

    /// A sample of the envelope. A phase ends in the sample after the one that
    /// reaches its end, and the next takes that one's step.
    fn envelope(&mut self, clock: u32) {
        if self.phase == Phase::Release && self.level == 0 {
            // Over, but a level written now falls again.
            return;
        }
        let lo = self.adsr & 0xFFFF;
        let hi = self.adsr >> 16;
        if self.phase == Phase::Attack && self.level == 0x7FFF {
            self.phase = Phase::Decay;
        }
        // Only these four bits of the level count, but the top is never there.
        let level = (self.level as u32 >> 11) & 0xF;
        if self.phase == Phase::Decay && self.level != 0x7FFF && level <= lo & 0xF {
            self.phase = Phase::Sustain;
        }
        let rate = match self.phase {
            Phase::Attack => Rate {
                shift: (lo >> 10) & 0x1F,
                step: (lo >> 8) & 3,
                exponential: lo & 0x8000 != 0,
                never: (lo >> 8) & 0x7F == 0x7F,
                ..Rate::default()
            },
            Phase::Decay => Rate {
                shift: (lo >> 4) & 0xF,
                decreasing: true,
                exponential: true,
                ..Rate::default()
            },
            Phase::Sustain => Rate {
                shift: (hi >> 8) & 0x1F,
                step: (hi >> 6) & 3,
                decreasing: hi & (1 << 14) != 0,
                exponential: hi & 0x8000 != 0,
                never: (hi >> 6) & 0x7F == 0x7F,
                ..Rate::default()
            },
            Phase::Release => Rate {
                shift: hi & 0x1F,
                decreasing: true,
                exponential: hi & (1 << 5) != 0,
                never: hi & 0x1F == 0x1F,
                ..Rate::default()
            },
            Phase::Off => return,
        };
        rate.tick(&mut self.level, clock);
    }

    /// The sound between the samples in the window.
    fn interpolate(&self) -> i32 {
        let i = ((self.counter >> 4) & 0xFF) as usize;
        let taps = [0xFF - i, 0x1FF - i, 0x100 + i, i];
        let taps = taps.iter().zip(self.window);
        let sum: i32 = taps.map(|(&k, s)| product(GAUSS[k] as i32, s as i32)).sum();
        sum >> 1
    }

    /// Move on in the samples read.
    fn play_on(&mut self, step: u32) {
        self.counter += step;
        while self.counter >= 0x1000 {
            self.counter -= 0x1000;
            let len = self.ring.len();
            self.window.copy_within(1.., 0);
            self.window[3] = self.ring[(self.next + len - self.left) % len];
            self.left -= 1;
        }
    }
}

// Every product keeps one bit below the result. A stage adds them up in full
// width, and only their sum is halved and clamped, as consoles do (nugget's
// tests/spu/reverb-core).

fn product(a: i32, b: i32) -> i32 {
    (a * b) >> 14
}

fn finish(sum: i32) -> i32 {
    clamp16(sum >> 1) as i32
}

/// How far a voice moves on in a sample, 1000h for one of its own. `by` is the
/// output of the voice below, if that modulates it: then the pitch is signed,
/// and is only limited after it (nugget's tests/spu/pitch-mod).
fn step(pitch: u16, by: Option<i32>) -> u32 {
    let step = match by {
        Some(out) => ((pitch as i16 as i32 * ((out + 0x8000) & !1)) >> 15) as u16,
        None => pitch,
    };
    step.min(0x3FFF) as u32
}

/// The reverb runs at 22.05 kHz, half the SPU's rate. A 39-tap filter takes
/// its input down to that and its output back up (psx-spx, "Reverb Buffer
/// Resampling"). These are every other tap; between them all are 0 but the
/// middle one, 4000h.
const TAPS: [i16; 20] = [
    -0x0001, 0x0002, -0x000A, 0x0023, -0x0067, 0x010A, -0x0268, 0x0534, -0x0B90, 0x2806, 0x2806,
    -0x0B90, 0x0534, -0x0268, 0x010A, -0x0067, 0x0023, -0x000A, 0x0002, -0x0001,
];

/// The filters of one side of the reverb. It works on the left side in one
/// sample and on the right in the next, so each side has its turn in every
/// other sample.
#[derive(Clone, Copy, Default)]
struct Resampler {
    /// The input in this side's turns, newest first.
    turns: [i16; 20],
    /// The input in the samples between them.
    between: [i16; 10],
    /// What the reverb made in each turn, newest first.
    made: [i16; 20],
}

/// Put `v` before the rest of `list`, whose last falls out.
fn push<const N: usize>(list: &mut [i16; N], v: i16) {
    list.copy_within(..N - 1, 1);
    list[0] = v;
}

fn clamp16(v: i32) -> i16 {
    v.clamp(-0x8000, 0x7FFF) as i16
}

impl Resampler {
    /// Take the next sample of input.
    fn take(&mut self, turn: bool, v: i16) {
        if turn {
            push(&mut self.turns, v);
        } else {
            push(&mut self.between, v);
        }
    }

    /// The reverb's input, in this side's turn.
    fn input(&self) -> i32 {
        let taps = TAPS.iter().zip(&self.turns);
        let sum: i32 = taps.map(|(&k, &v)| product(k as i32, v as i32)).sum();
        // The middle tap, 19 samples back.
        finish(sum + self.between[9] as i32)
    }

    /// The next sample of output. In this side's turn that is once the reverb
    /// has made its own; in the others only the middle tap meets one.
    fn output(&self, turn: bool) -> i32 {
        if !turn {
            return self.made[9] as i32;
        }
        let taps = TAPS.iter().zip(&self.made);
        let sum: i32 = taps.map(|(&k, &v)| (k as i32 * v as i32) >> 13).sum();
        finish(sum)
    }
}

/// What goes between the data port or DMA and sound RAM waits here. One
/// halfword moves in each voice's turn (nugget's tests/spu/transfer).
#[derive(Clone, Default)]
struct Fifo {
    data: [u16; FIFO],
    first: usize,
    len: usize,
    /// It moves: into sound RAM until it is empty, or for a DMA read from there
    /// until it is full.
    moves: bool,
    /// A DMA read's, once it was found full.
    full: bool,
    /// What it gave last, and gives again once it is empty.
    last: u16,
}

impl Fifo {
    /// One more is lost when it is full.
    fn push(&mut self, v: u16) {
        if self.len < FIFO {
            self.data[(self.first + self.len) % FIFO] = v;
            self.len += 1;
        }
    }

    fn pop(&mut self) -> u16 {
        if self.len > 0 {
            self.last = self.data[self.first];
            self.first = (self.first + 1) % FIFO;
            self.len -= 1;
        }
        self.last
    }

    fn clear(&mut self) {
        (self.len, self.moves, self.full) = (0, false, false);
    }
}

/// SPUCNT's transfer modes.
const BY_HAND: u16 = 1;
const DMA_WRITE: u16 = 2;
const DMA_READ: u16 = 3;

#[derive(Clone)]
pub struct Spu {
    pub ram: Vec<u8>,
    regs: [u16; 0x200],
    voices: [Voice; 24],
    main_vol: [Volume; 2],
    cnt: u16,
    stat_irq: bool,
    /// SPUSTAT but for its interrupt and capture bits, put together as each
    /// sample starts.
    status: u16,
    transfer_addr: u32,
    fifo: Fifo,
    endx: u32,
    /// Voices keyed on and off since the last look at them.
    keys: [u32; 2],
    /// The voices the last look keyed on.
    keyed: u32,
    noise_level: u16,
    noise_timer: i32,
    reverb_addr: u32,
    /// Its output, with a bit below the result.
    reverb_out: [i32; 2],
    /// Whose turn was last: the left side's (0) or the right's, which is in
    /// the samples that look at the keys (nugget's tests/spu/mute).
    reverb_side: usize,
    resamplers: [Resampler; 2],
    /// The registers it has taken in this step.
    reverb_regs: [u16; 32],
    /// Where the next sample goes in the capture buffers.
    capture: u32,
    /// The sample being made: its next turn, the sums of the voices' products
    /// and of what goes to the reverb, and the drive's audio.
    turn: usize,
    mix: [i32; 2],
    send: [i32; 2],
    drive: (i16, i16),
    /// It interrupts, which is still to be raised.
    raised: bool,
    /// Counts samples. Envelopes and volume sweeps all step by it.
    clock: u32,
    /// The clock the sample being made started at, or else the next one's.
    next_sample: u64,
    pub samples: Vec<f32>,
}

impl Default for Spu {
    fn default() -> Self {
        Self::new()
    }
}

impl Spu {
    pub fn new() -> Spu {
        Spu {
            ram: vec![0; RAM],
            regs: [0; 0x200],
            voices: [Voice::default(); 24],
            main_vol: [Volume::default(); 2],
            cnt: 0,
            stat_irq: false,
            status: 0,
            transfer_addr: 0,
            fifo: Fifo::default(),
            endx: 0,
            keys: [0; 2],
            keyed: 0,
            noise_level: 1,
            noise_timer: 0,
            reverb_addr: 0,
            reverb_out: [0; 2],
            reverb_side: 0,
            resamplers: [Resampler::default(); 2],
            reverb_regs: [0; 32],
            capture: 0,
            turn: 0,
            mix: [0; 2],
            send: [0; 2],
            drive: (0, 0),
            raised: false,
            clock: CLOCK,
            next_sample: CYCLES_PER_SAMPLE,
            samples: Vec::new(),
        }
    }

    /// Whether it is switched on.
    pub fn on(&self) -> bool {
        self.cnt & (1 << 15) != 0
    }

    fn irq_enabled(&self) -> bool {
        self.on() && self.cnt & (1 << 6) != 0
    }

    fn irq_addr(&self) -> u32 {
        (self.regs[0xD2] as u32) * 8
    }

    /// Touching `addr` in sound RAM. Returns whether that interrupts.
    fn touch(&mut self, addr: u32, len: u32) -> bool {
        if !self.irq_enabled() || self.stat_irq {
            return false;
        }
        let irq = self.irq_addr();
        if irq >= addr && irq < addr + len {
            self.stat_irq = true;
            return true;
        }
        false
    }

    pub fn next_event(&self) -> u64 {
        if self.raised || self.irq_enabled() && !self.stat_irq {
            self.next_sample + OUTPUT as u64 * TURN
        } else {
            u64::MAX
        }
    }

    /// Go on to `clock`, taking drive audio from `cd`. Returns whether the
    /// SPU interrupts.
    pub fn run(&mut self, clock: u64, cd: &mut VecDeque<(i16, i16)>) -> bool {
        let mut irq = false;
        while self.next_sample <= clock {
            let turns = (clock - self.next_sample) / TURN + 1;
            if turns <= OUTPUT as u64 {
                self.turns(turns as usize, cd);
                break;
            }
            self.turns(OUTPUT + 1, cd);
            irq |= std::mem::take(&mut self.raised);
            self.turn = 0;
            self.next_sample += CYCLES_PER_SAMPLE;
        }
        irq
    }

    /// The turns of a sample before turn `to` that are still to come.
    fn turns(&mut self, to: usize, cd: &mut VecDeque<(i16, i16)>) {
        let from = self.turn;
        if to <= from {
            return;
        }
        self.turn = to;
        let due = |turn: usize| from <= turn && turn < to;
        if due(0) {
            self.clock = self.clock.wrapping_add(1);
            self.capture = (self.capture + 1) & 0x1FF;
            self.status = self.put_status();
            self.drive = cd.pop_front().unwrap_or((0, 0));
            self.mix = [0; 2];
            self.send = [0; 2];
            self.reverb_goes_on();
            self.look_at_keys();
            self.step_noise();
        }
        if from < VOICES {
            self.voice_turns(from..to.min(VOICES));
        }
        if due(MIX) {
            self.mix_drive();
        }
        if from <= MIX && to > REVERB {
            self.reverb_regs.copy_from_slice(&self.regs[0xE0..0x100]);
        } else if to > MIX {
            for (i, turn) in REVERB_TURNS.into_iter().enumerate() {
                if due(turn) {
                    self.reverb_regs[i] = self.regs[0xE0 + i];
                }
            }
        }
        if due(REVERB) {
            let hit = self.reverb(self.send.map(finish));
            self.raised |= hit;
        }
        if due(OUTPUT) {
            let mut out = [0f32; 2];
            for c in 0..2 {
                let sum = finish(self.mix[c] + self.reverb_out[c]);
                let v = (sum * self.main_vol[c].level) >> 15;
                self.main_vol[c].tick(self.clock);
                out[c] = clamp16(v) as f32 / 32768.0;
            }
            self.samples.extend_from_slice(&out);
        }
    }

    /// The turns of `voices`: a sample of each, to the output and the reverb.
    fn voice_turns(&mut self, voices: std::ops::Range<usize>) {
        // Registers of a bit to a voice come in pairs.
        let bits = |i: usize| self.regs[i] as u32 | (self.regs[i + 1] as u32) << 16;
        let (modulated, noise, reverb) = (bits(0xC8), bits(0xCA), bits(0xCC));
        let (mut mix, mut send) = (self.mix, self.send);
        for v in voices {
            if self.fifo.moves {
                self.transfer();
            }
            let set = |bits: u32| bits & (1 << v) != 0;
            let modulator = (set(modulated) && v > 0).then(|| self.voices[v - 1].out);
            let (s, irq) = self.voice(v, modulator, set(noise));
            self.raised |= irq;
            for c in 0..2 {
                // A volume written now is heard from the next sample on.
                let vol = &mut self.voices[v].vol[c];
                let p = product(s, vol.level);
                vol.tick(self.clock);
                mix[c] += p;
                if set(reverb) {
                    send[c] += p;
                }
            }
            if v == 1 || v == 3 {
                self.write_capture(if v == 1 { 0x800 } else { 0xC00 }, s);
            }
        }
        (self.mix, self.send) = (mix, send);
    }

    /// After the voices: mute, and the drive's audio.
    fn mix_drive(&mut self) {
        // Mute silences the voices, and what they send to the reverb, but
        // not the drive's audio.
        if self.cnt & (1 << 14) == 0 {
            self.mix = [0; 2];
            self.send = [0; 2];
        }
        let (l, r) = self.drive;
        for (c, v) in [l as i32, r as i32].into_iter().enumerate() {
            self.write_capture(c as u32 * 0x400, v);
            if self.cnt & 1 != 0 {
                let p = product(v, self.regs[0xD8 + c] as i16 as i32);
                self.mix[c] += p;
                if self.cnt & 4 != 0 {
                    self.send[c] += p;
                }
            }
        }
    }

    fn write_capture(&mut self, base: u32, v: i32) {
        // The position went on as the sample started.
        let a = base + (self.capture.wrapping_sub(1) & 0x1FF) * 2;
        let b = (v.clamp(-32768, 32767) as i16).to_le_bytes();
        self.ram[a as usize..a as usize + 2].copy_from_slice(&b);
        let irq = self.touch(a, 2);
        self.raised |= irq;
    }

    fn step_noise(&mut self) {
        let shift = (self.cnt >> 10) & 0xF;
        let step = ((self.cnt >> 8) & 3) as i32 + 4;
        self.noise_timer -= step;
        let l = self.noise_level;
        let parity = ((l >> 15) ^ (l >> 12) ^ (l >> 11) ^ (l >> 10) ^ 1) & 1;
        if self.noise_timer < 0 {
            self.noise_level = l.wrapping_mul(2) | parity;
            self.noise_timer += 0x20000 >> shift;
            if self.noise_timer < 0 {
                self.noise_timer += 0x20000 >> shift;
            }
        }
    }

    /// One sample of voice `v`, before volume, and whether it interrupts.
    ///
    /// A voice reads its sample whether it is heard or not, and only a pitch
    /// of 0 stops it (nugget's tests/spu/silent-pitch and offvoice).
    fn voice(&mut self, v: usize, modulator: Option<i32>, noise: bool) -> (i32, bool) {
        // Whether the interrupt is on counts both as the address is read and
        // now, a sample later.
        let on = self.cnt & (1 << 15) != 0;
        let watched = (self.cnt & 0x8040 == 0x8040).then_some(self.regs[0xD2] as u32 * 8);
        let vo = &mut self.voices[v];
        let irq = std::mem::take(&mut vo.hit) && watched.is_some() && !self.stat_irq;
        self.stat_irq |= irq;
        if std::mem::take(&mut vo.ended) {
            self.endx |= 1 << v;
        }
        // The level counts as the last sample left it.
        vo.out = match vo.level {
            0 => 0,
            level if noise => (self.noise_level as i16 as i32 * level) >> 15,
            level => (vo.interpolate() * level) >> 15,
        };
        vo.out = clamp16(vo.out) as i32;
        if vo.starting > 0 {
            if vo.starting == START - 1 {
                self.endx &= !(1 << v);
            }
            vo.start(&self.ram, watched);
            if !on {
                vo.phase = Phase::Off;
            }
            vo.level = 0;
            vo.starting -= 1;
            if vo.starting > 0 {
                return (vo.out, irq);
            }
        } else if vo.read(&self.ram, watched) || !on {
            // Silent at an end without a repeat. Switched off, the SPU holds
            // every envelope at 0, and what was playing, or started since,
            // doesn't come back with it. All the rest goes on (nugget's
            // tests/spu/spu-off).
            vo.phase = Phase::Off;
            vo.level = 0;
        } else {
            vo.envelope(self.clock);
        }
        vo.play_on(step(vo.pitch, modulator));
        (vo.out, irq)
    }

    /// The reverb's part of a sample: a step of one side, from `input`, and
    /// the next output of both. Returns whether that interrupts.
    ///
    /// While it is switched off its buffer isn't written, but what it holds is
    /// still played (nugget's tests/spu/revread). A game that switches the
    /// reverb off as the BIOS's sound fades repeats the end of that until it
    /// sets the SPU up, on a console too.
    fn reverb(&mut self, input: [i32; 2]) -> bool {
        let side = 1 - self.reverb_side;
        self.reverb_side = side;
        let on = self.cnt & (1 << 7) != 0;
        let base = (self.regs[0xD1] as u32) * 8;
        let at = self.reverb_addr;
        for (c, filter) in self.resamplers.iter_mut().enumerate() {
            filter.take(c == side, clamp16(input[c]));
        }
        let addr = |off: u32| -> usize {
            // The offset is taken as 19 bits, and wraps once, at the top.
            let mut a = at + (off & 0x7FFFF);
            if a > 0x7FFFF {
                a = a - 0x80000 + base;
            }
            (a & 0x7FFFE) as usize
        };
        // Every address read or written is compared with the interrupt's.
        let irq_addr = self.irq_addr() as usize;
        let hit = std::cell::Cell::new(false);
        let rd = |ram: &[u8], off: u32| -> i32 {
            let a = addr(off);
            hit.set(hit.get() | (a == irq_addr));
            i16::from_le_bytes([ram[a], ram[a + 1]]) as i32
        };
        // The registers, by number: a volume, and an address. Most come in
        // pairs, left and right.
        let vol = |i: usize| self.reverb_regs[i] as i16 as i32;
        let m = |i: usize| (self.reverb_regs[i] as u32) * 8;
        // -(-8000h) doesn't fit.
        let negated = |v: i32| (-v).min(0x7FFF);
        let (d_apf1, d_apf2) = (m(0), m(1));
        let (v_iir, v_wall, v_apf1, v_apf2) = (vol(2), vol(7), vol(8), vol(9));
        let lin = product(self.resamplers[side].input(), vol(30 + side));
        let reflect = |from: i32, was: i32| {
            let input = finish(lin + product(from, v_wall));
            let kept = match (v_iir, was) {
                (-0x8000, -0x8000) => 0,
                // 1 - vIIR is 2, which doesn't fit, and comes out as -2.
                (-0x8000, _) => -4 * was,
                _ => product(was, (0x8000 - v_iir) & !1),
            };
            finish(product(input, v_iir) + kept)
        };
        let store = |ram: &mut [u8], off: u32, v: i32| {
            let a = addr(off);
            hit.set(hit.get() | (a == irq_addr));
            if on {
                ram[a..a + 2].copy_from_slice(&(v as i16).to_le_bytes());
            }
        };
        // Reads and stores take turns, so the order counts where two of the
        // addresses are the same.
        let ram = &mut self.ram;
        let (m_same, m_diff) = (m(10 + side), m(18 + side));
        let same = reflect(rd(ram, m(16 + side)), rd(ram, m_same.wrapping_sub(2)));
        store(ram, m_same, same);
        // From the other side.
        let diff = reflect(rd(ram, m(25 - side)), rd(ram, m_diff.wrapping_sub(2)));
        let mut comb = product(rd(ram, m(12 + side)), vol(3));
        store(ram, m_diff, diff);
        for (at, v) in [(14, 4), (20, 5), (22, 6)] {
            comb += product(rd(ram, m(at + side)), vol(v));
        }
        let (m_apf1, m_apf2) = (m(26 + side), m(28 + side));
        let back1 = rd(ram, m_apf1.wrapping_sub(d_apf1));
        let back2 = rd(ram, m_apf2.wrapping_sub(d_apf2));
        let apf1 = finish(comb + product(back1, negated(v_apf1)));
        store(ram, m_apf1, apf1);
        // What the first all-pass hands on is a part of the second's sum.
        let through = product(apf1, v_apf1) + 2 * back1;
        let apf2 = finish(through + product(back2, negated(v_apf2)));
        store(ram, m_apf2, apf2);
        let out = finish(product(apf2, v_apf2) + 2 * back2);
        let hit = hit.get();
        push(&mut self.resamplers[side].made, out as i16);
        for (c, filter) in self.resamplers.iter().enumerate() {
            let volume = self.regs[0xC2 + c] as i16 as i32;
            self.reverb_out[c] = product(filter.output(c == side), volume);
        }
        hit && self.touch(irq_addr as u32, 2)
    }

    /// The reverb's address goes on as the sample after the right side's
    /// starts.
    fn reverb_goes_on(&mut self) {
        if self.reverb_side == 1 {
            let base = (self.regs[0xD1] as u32) * 8;
            self.reverb_addr = ((self.reverb_addr + 2) & 0x7FFFE).max(base);
        }
    }

    /// See which keys were written, in every other sample.
    fn look_at_keys(&mut self) {
        if self.clock & 1 == 0 {
            return;
        }
        // A voice doesn't see its keys with its own key-on, nor in the look
        // after it (nugget's tests/spu/key-timing).
        let [on, off] = std::mem::take(&mut self.keys);
        let on = on & !self.keyed;
        self.key_off(off & !self.keyed & !on);
        self.keyed = on;
        for (v, vo) in self.voices.iter_mut().enumerate() {
            if on & (1 << v) != 0 {
                vo.starting = START;
            }
        }
    }

    fn key_off(&mut self, bits: u32) {
        for (v, vo) in self.voices.iter_mut().enumerate() {
            if bits & (1 << v) != 0 && vo.phase != Phase::Off {
                vo.phase = Phase::Release;
            }
        }
    }

    pub fn read(&self, addr: u32) -> u16 {
        let i = ((addr - 0x1F80_1C00) / 2) as usize;
        match i {
            0..=0xBF if i & 7 == 6 => self.voices[i / 8].level as u16,
            0..=0xBF if i & 7 == 7 => (self.voices[i / 8].repeat / 8) as u16,
            0xCE => self.endx as u16,
            0xDC => self.main_vol[0].level as u16,
            0xDD => self.main_vol[1].level as u16,
            0x100..0x130 => self.voices[(i - 0x100) / 2].vol[i & 1].level as u16,
            0xCF => (self.endx >> 16) as u16,
            0xD5 => self.cnt,
            0xD7 => {
                let mut s = self.status;
                if self.stat_irq {
                    s |= 1 << 6;
                }
                if self.capture >= 0x100 {
                    s |= 1 << 11;
                }
                s
            }
            0x130.. => 0,
            _ => self.regs[i],
        }
    }

    /// Returns whether the write interrupts.
    pub fn write(&mut self, addr: u32, v: u16) -> bool {
        let i = ((addr - 0x1F80_1C00) / 2) as usize;
        if i >= 0x100 {
            return false;
        }
        self.regs[i] = v;
        if i < 0xC0 {
            let vo = &mut self.voices[i / 8];
            match i & 7 {
                0 => vo.vol[0].reg = v,
                1 => vo.vol[1].reg = v,
                2 => vo.pitch = v,
                3 => vo.start = (v as u32) * 8,
                4 => vo.adsr = (vo.adsr & 0xFFFF_0000) | v as u32,
                5 => vo.adsr = (vo.adsr & 0xFFFF) | (v as u32) << 16,
                // One that ended stays silent (nugget's tests/spu/envx-write).
                6 if vo.phase != Phase::Off => vo.level = v as i16 as i32,
                6 => {}
                _ => {
                    vo.repeat = (v as u32) * 8;
                    // Loop starts leave it, but for those of the first
                    // header as a note starts (nugget's tests/spu/konlatch).
                    vo.repeat_written = vo.starting <= 1;
                }
            }
            return false;
        }
        match i {
            0xC0 => self.main_vol[0].reg = v,
            0xC1 => self.main_vol[1].reg = v,
            // A second write before they are looked at replaces the first.
            0xC4..=0xC7 => {
                let keys = &mut self.keys[(i - 0xC4) / 2];
                let shift = (i & 1) * 16;
                *keys = *keys & !(0xFFFF << shift) | (v as u32) << shift;
            }
            // Whatever is written (nugget's tests/spu/endx).
            0xCE => self.endx &= !0xFFFF,
            0xCF => self.endx &= 0xFFFF,
            0xD1 => self.reverb_addr = (v as u32) * 8,
            0xD2 => return self.transfer_irq(),
            0xD3 => {
                self.transfer_addr = (v as u32) * 8;
                if self.mode() == DMA_READ {
                    self.fifo.clear();
                    self.fifo.moves = true;
                }
                return self.transfer_irq();
            }
            // They wait for a write to SPUCNT. In the DMA modes they are lost.
            0xD4 if self.mode() <= BY_HAND => self.fifo.push(v),
            0xD5 => {
                let was = self.mode();
                self.cnt = v;
                self.set_mode(was);
                if !self.irq_enabled() {
                    self.stat_irq = false;
                    for vo in &mut self.voices {
                        vo.hit = false;
                    }
                }
                // One acknowledged before the sample's end is raised by now.
                return std::mem::take(&mut self.raised) | self.transfer_irq();
            }
            _ => {}
        }
        false
    }

    fn mode(&self) -> u16 {
        (self.cnt >> 4) & 3
    }

    /// SPUCNT was written, and the transfer mode before that is `was`.
    fn set_mode(&mut self, was: u16) {
        let mode = self.mode();
        // To a DMA mode and from one, what is in the FIFO is lost: also the
        // end of a DMA write that isn't waited for.
        if mode != was && (mode | was) & 2 != 0 {
            self.fifo.clear();
        }
        match mode {
            // Each write starts what is there by now, and no other mode but
            // the DMA's stops it.
            BY_HAND => self.fifo.moves = self.fifo.len > 0,
            DMA_READ if was != DMA_READ => self.fifo.moves = true,
            _ => {}
        }
    }

    fn put_status(&self) -> u16 {
        let mut s = self.cnt & 0x3F;
        if self.asks() {
            let reads = self.mode() == DMA_READ;
            s |= 1 << 7 | if reads { 1 << 8 } else { 1 << 9 };
        }
        if self.fifo.moves && self.mode() != DMA_READ {
            s |= 1 << 10;
        }
        s
    }

    /// Whether the transfer address interrupts. The SPU compares it with the
    /// interrupt address all the time, not only as data moves.
    fn transfer_irq(&mut self) -> bool {
        self.touch(self.transfer_addr, 2)
    }

    /// Move a halfword between the FIFO and sound RAM.
    // Seldom, so kept out of the loop over the voices.
    #[inline(never)]
    fn transfer(&mut self) {
        let a = self.transfer_addr as usize & (RAM - 2);
        if self.mode() == DMA_READ {
            if self.fifo.len == FIFO {
                // Seen in the turn after the one that filled it.
                (self.fifo.moves, self.fifo.full) = (false, true);
                return;
            }
            self.fifo
                .push(u16::from_le_bytes([self.ram[a], self.ram[a + 1]]));
        } else {
            let v = self.fifo.pop();
            self.ram[a..a + 2].copy_from_slice(&v.to_le_bytes());
            self.fifo.moves = self.fifo.len > 0;
        }
        self.transfer_addr = (self.transfer_addr + 2) & (RAM as u32 - 1);
        let irq = self.transfer_irq();
        self.raised |= irq;
    }

    /// Whether the FIFO is ready for a block of DMA.
    fn asks(&self) -> bool {
        match self.mode() {
            DMA_WRITE => self.fifo.len == 0,
            DMA_READ => self.fifo.full,
            _ => false,
        }
    }

    /// Whether it asks for its DMA, which it does only while switched on.
    pub fn dma_request(&self) -> bool {
        self.on() && self.asks()
    }

    /// When it will ask for its DMA, if it doesn't yet.
    pub fn next_request(&self) -> Option<u64> {
        if !self.on() || !self.fifo.moves {
            return None;
        }
        let turns = match self.mode() {
            DMA_WRITE => self.fifo.len,
            DMA_READ => FIFO - self.fifo.len + 1,
            _ => return None,
        };
        let turn = self.turn.min(VOICES) + turns - 1;
        let sample = self.next_sample + (turn / VOICES) as u64 * CYCLES_PER_SAMPLE;
        Some(sample + (turn % VOICES) as u64 * TURN)
    }

    /// DMA gives a halfword, which is lost in any other mode.
    pub fn dma_write(&mut self, v: u16) {
        if self.mode() == DMA_WRITE {
            self.fifo.push(v);
            self.fifo.moves = true;
        }
    }

    /// DMA takes a halfword.
    pub fn dma_read(&mut self) -> u16 {
        if self.mode() != DMA_READ {
            return 0xFFFF;
        }
        (self.fifo.moves, self.fifo.full) = (true, false);
        self.fifo.pop()
    }

    pub fn take_samples(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.samples)
    }
}

/// The interpolation table, from psx-spx ("4-Point Gaussian Interpolation").
#[rustfmt::skip]
const GAUSS: [i16; 512] = [
    -0x001, -0x001, -0x001, -0x001, -0x001, -0x001, -0x001, -0x001,
    -0x001, -0x001, -0x001, -0x001, -0x001, -0x001, -0x001, -0x001,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0001,
    0x0001, 0x0001, 0x0001, 0x0002, 0x0002, 0x0002, 0x0003, 0x0003,
    0x0003, 0x0004, 0x0004, 0x0005, 0x0005, 0x0006, 0x0007, 0x0007,
    0x0008, 0x0009, 0x0009, 0x000a, 0x000b, 0x000c, 0x000d, 0x000e,
    0x000f, 0x0010, 0x0011, 0x0012, 0x0013, 0x0015, 0x0016, 0x0018,
    0x0019, 0x001b, 0x001c, 0x001e, 0x0020, 0x0021, 0x0023, 0x0025,
    0x0027, 0x0029, 0x002c, 0x002e, 0x0030, 0x0033, 0x0035, 0x0038,
    0x003a, 0x003d, 0x0040, 0x0043, 0x0046, 0x0049, 0x004d, 0x0050,
    0x0054, 0x0057, 0x005b, 0x005f, 0x0063, 0x0067, 0x006b, 0x006f,
    0x0074, 0x0078, 0x007d, 0x0082, 0x0087, 0x008c, 0x0091, 0x0096,
    0x009c, 0x00a1, 0x00a7, 0x00ad, 0x00b3, 0x00ba, 0x00c0, 0x00c7,
    0x00cd, 0x00d4, 0x00db, 0x00e3, 0x00ea, 0x00f2, 0x00fa, 0x0101,
    0x010a, 0x0112, 0x011b, 0x0123, 0x012c, 0x0135, 0x013f, 0x0148,
    0x0152, 0x015c, 0x0166, 0x0171, 0x017b, 0x0186, 0x0191, 0x019c,
    0x01a8, 0x01b4, 0x01c0, 0x01cc, 0x01d9, 0x01e5, 0x01f2, 0x0200,
    0x020d, 0x021b, 0x0229, 0x0237, 0x0246, 0x0255, 0x0264, 0x0273,
    0x0283, 0x0293, 0x02a3, 0x02b4, 0x02c4, 0x02d6, 0x02e7, 0x02f9,
    0x030b, 0x031d, 0x0330, 0x0343, 0x0356, 0x036a, 0x037e, 0x0392,
    0x03a7, 0x03bc, 0x03d1, 0x03e7, 0x03fc, 0x0413, 0x042a, 0x0441,
    0x0458, 0x0470, 0x0488, 0x04a0, 0x04b9, 0x04d2, 0x04ec, 0x0506,
    0x0520, 0x053b, 0x0556, 0x0572, 0x058e, 0x05aa, 0x05c7, 0x05e4,
    0x0601, 0x061f, 0x063e, 0x065c, 0x067c, 0x069b, 0x06bb, 0x06dc,
    0x06fd, 0x071e, 0x0740, 0x0762, 0x0784, 0x07a7, 0x07cb, 0x07ef,
    0x0813, 0x0838, 0x085d, 0x0883, 0x08a9, 0x08d0, 0x08f7, 0x091e,
    0x0946, 0x096f, 0x0998, 0x09c1, 0x09eb, 0x0a16, 0x0a40, 0x0a6c,
    0x0a98, 0x0ac4, 0x0af1, 0x0b1e, 0x0b4c, 0x0b7a, 0x0ba9, 0x0bd8,
    0x0c07, 0x0c38, 0x0c68, 0x0c99, 0x0ccb, 0x0cfd, 0x0d30, 0x0d63,
    0x0d97, 0x0dcb, 0x0e00, 0x0e35, 0x0e6b, 0x0ea1, 0x0ed7, 0x0f0f,
    0x0f46, 0x0f7f, 0x0fb7, 0x0ff1, 0x102a, 0x1065, 0x109f, 0x10db,
    0x1116, 0x1153, 0x118f, 0x11cd, 0x120b, 0x1249, 0x1288, 0x12c7,
    0x1307, 0x1347, 0x1388, 0x13c9, 0x140b, 0x144d, 0x1490, 0x14d4,
    0x1517, 0x155c, 0x15a0, 0x15e6, 0x162c, 0x1672, 0x16b9, 0x1700,
    0x1747, 0x1790, 0x17d8, 0x1821, 0x186b, 0x18b5, 0x1900, 0x194b,
    0x1996, 0x19e2, 0x1a2e, 0x1a7b, 0x1ac8, 0x1b16, 0x1b64, 0x1bb3,
    0x1c02, 0x1c51, 0x1ca1, 0x1cf1, 0x1d42, 0x1d93, 0x1de5, 0x1e37,
    0x1e89, 0x1edc, 0x1f2f, 0x1f82, 0x1fd6, 0x202a, 0x207f, 0x20d4,
    0x2129, 0x217f, 0x21d5, 0x222c, 0x2282, 0x22da, 0x2331, 0x2389,
    0x23e1, 0x2439, 0x2492, 0x24eb, 0x2545, 0x259e, 0x25f8, 0x2653,
    0x26ad, 0x2708, 0x2763, 0x27be, 0x281a, 0x2876, 0x28d2, 0x292e,
    0x298b, 0x29e7, 0x2a44, 0x2aa1, 0x2aff, 0x2b5c, 0x2bba, 0x2c18,
    0x2c76, 0x2cd4, 0x2d33, 0x2d91, 0x2df0, 0x2e4f, 0x2eae, 0x2f0d,
    0x2f6c, 0x2fcc, 0x302b, 0x308b, 0x30ea, 0x314a, 0x31aa, 0x3209,
    0x3269, 0x32c9, 0x3329, 0x3389, 0x33e9, 0x3449, 0x34a9, 0x3509,
    0x3569, 0x35c9, 0x3629, 0x3689, 0x36e8, 0x3748, 0x37a8, 0x3807,
    0x3867, 0x38c6, 0x3926, 0x3985, 0x39e4, 0x3a43, 0x3aa2, 0x3b00,
    0x3b5f, 0x3bbd, 0x3c1b, 0x3c79, 0x3cd7, 0x3d35, 0x3d92, 0x3def,
    0x3e4c, 0x3ea9, 0x3f05, 0x3f62, 0x3fbd, 0x4019, 0x4074, 0x40d0,
    0x412a, 0x4185, 0x41df, 0x4239, 0x4292, 0x42eb, 0x4344, 0x439c,
    0x43f4, 0x444c, 0x44a3, 0x44fa, 0x4550, 0x45a6, 0x45fc, 0x4651,
    0x46a6, 0x46fa, 0x474e, 0x47a1, 0x47f4, 0x4846, 0x4898, 0x48e9,
    0x493a, 0x498a, 0x49d9, 0x4a29, 0x4a77, 0x4ac5, 0x4b13, 0x4b5f,
    0x4bac, 0x4bf7, 0x4c42, 0x4c8d, 0x4cd7, 0x4d20, 0x4d68, 0x4db0,
    0x4df7, 0x4e3e, 0x4e84, 0x4ec9, 0x4f0e, 0x4f52, 0x4f95, 0x4fd7,
    0x5019, 0x505a, 0x509a, 0x50da, 0x5118, 0x5156, 0x5194, 0x51d0,
    0x520c, 0x5247, 0x5281, 0x52ba, 0x52f3, 0x532a, 0x5361, 0x5397,
    0x53cc, 0x5401, 0x5434, 0x5467, 0x5499, 0x54ca, 0x54fa, 0x5529,
    0x5558, 0x5585, 0x55b2, 0x55de, 0x5609, 0x5632, 0x565b, 0x5684,
    0x56ab, 0x56d1, 0x56f6, 0x571b, 0x573e, 0x5761, 0x5782, 0x57a3,
    0x57c3, 0x57e2, 0x57ff, 0x581c, 0x5838, 0x5853, 0x586d, 0x5886,
    0x589e, 0x58b5, 0x58cb, 0x58e0, 0x58f4, 0x5907, 0x5919, 0x592a,
    0x593a, 0x5949, 0x5958, 0x5965, 0x5971, 0x597c, 0x5986, 0x598f,
    0x5997, 0x599e, 0x59a4, 0x59a9, 0x59ad, 0x59b0, 0x59b2, 0x59b3,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plays_a_looping_voice() {
        let mut s = Spu::new();
        // One block at 0x1000: loop start, loop end and repeat, all samples 0x7.
        let block: Vec<u8> = [0x00, 0x07].into_iter().chain([0x77; 14]).collect();
        s.ram[0x1000..0x1010].copy_from_slice(&block);
        s.write(0x1F80_1DAA, 0xC000);
        s.write(0x1F80_1D80, 0x3FFF);
        s.write(0x1F80_1D82, 0x3FFF);
        s.write(0x1F80_1C00, 0x3FFF);
        s.write(0x1F80_1C02, 0x3FFF);
        s.write(0x1F80_1C04, 0x1000);
        s.write(0x1F80_1C06, 0x1000 / 8);
        s.write(0x1F80_1C08, 0x0000); // fastest attack
        s.write(0x1F80_1C0A, 0x0000);
        s.write(0x1F80_1D88, 1);
        let mut cd = VecDeque::new();
        s.run(end(&s, 100), &mut cd);
        let out = s.take_samples();
        assert_eq!(out.len(), 200);
        assert!(out[150] > 0.1, "{}", out[150]);
        assert_eq!(s.read(0x1F80_1D9C) & 1, 1);
    }

    /// An SPU, on, whose interrupt is on for `addr`.
    fn watching(addr: u32) -> Spu {
        let mut s = Spu::new();
        s.write(0x1F80_1DA4, (addr / 8) as u16);
        s.write(0x1F80_1DA6, 0xF000);
        s.write(0x1F80_1DAA, 0x8040);
        s
    }

    #[test]
    fn keying_a_voice_on_at_the_interrupt_address_interrupts() {
        for (irq, comes) in [(0x1000, true), (0x1008, false), (0x1010, false)] {
            let mut s = watching(irq);
            s.write(0x1F80_1C06, 0x1000 / 8);
            s.write(0x1F80_1D88, 1);
            assert_eq!(pass(&mut s, 3), comes, "{irq:x}");
        }
    }

    /// Let `count` samples pass. Returns whether the SPU interrupts.
    fn pass(s: &mut Spu, count: u64) -> bool {
        assert_eq!(s.turn, 0);
        s.run(end(s, count), &mut VecDeque::new())
    }

    /// The last clock of the next `count` samples.
    fn end(s: &Spu, count: u64) -> u64 {
        s.next_sample + count * CYCLES_PER_SAMPLE - 1
    }

    /// The reverb's part of a sample, from `input`.
    fn reverb(s: &mut Spu, input: [i32; 2]) {
        s.reverb_regs.copy_from_slice(&s.regs[0xE0..0x100]);
        s.reverb(input);
        s.reverb_goes_on();
    }

    /// An SPU, on, whose voices are ready for a note on a block that repeats.
    fn ready() -> Spu {
        let mut s = Spu::new();
        s.ram[0x1000..0x1010].copy_from_slice(&[0x77; 16]);
        s.ram[0x1000..0x1002].copy_from_slice(&[0, 7]);
        s.write(0x1F80_1DAA, 0xC000);
        for v in 0..24 {
            s.write(0x1F80_1C04 + v * 16, 0x1000);
            s.write(0x1F80_1C06 + v * 16, 0x1000 / 8);
        }
        s
    }

    fn envelope(s: &mut Spu, v: u32) -> u16 {
        s.read(0x1F80_1C0C + v * 16)
    }

    #[test]
    fn a_voice_keyed_on_as_the_spu_is_switched_on_is_heard() {
        // Whichever of two samples the key-on comes in.
        for early in 1..=2 {
            let heard = |off: u64| {
                let mut s = ready();
                pass(&mut s, 100);
                assert_eq!(s.read(0x1F80_1D9C) & 1, 0);
                s.endx = 1;
                s.write(0x1F80_1DAA, 0x4000);
                pass(&mut s, early);
                s.write(0x1F80_1D88, 1);
                if off > 0 {
                    pass(&mut s, off);
                }
                s.write(0x1F80_1DAA, 0xC000);
                pass(&mut s, 50);
                // Either way it was taken.
                assert_eq!(s.regs[0xC4], 1);
                (envelope(&mut s, 0) != 0, s.endx & 1)
            };
            assert!(heard(0).0, "{early}");
            assert!(heard(1).0, "{early}");
            assert!(!heard(4).0, "{early}");
        }
    }

    #[test]
    fn a_sample_made_in_parts_is_the_same() {
        const END: u64 = 300 * CYCLES_PER_SAMPLE;
        let play = |step: u64| {
            let mut s = ready();
            for (reg, v) in [
                (0x1C00, 0x3FFF),
                (0x1C08, 0x000F),
                (0x1C12, 0x8040),
                (0x1D80, 0x3FFF),
                (0x1D82, 0x3FFF),
                (0x1D84, 0x3FFF),
                (0x1D98, 3),
                (0x1D88, 3),
                (0x1DA2, 0xF000),
                (0x1DC4, 0x7FFF),
                (0x1DD4, 0x0100),
                (0x1DFC, 0x7FFF),
                // Reached by voice 1's capture.
                (0x1DA4, 0x880 / 8),
                (0x1DAA, 0xC0C0),
            ] {
                s.write(0x1F80_0000 + reg, v);
            }
            let mut cd = VecDeque::from([(100, 200); 300]);
            let (mut now, mut raised) = (0, None);
            while now < END {
                // As the machine: it stops for the event, if not before.
                now = (now + step).min(s.next_event()).min(END);
                if s.run(now, &mut cd) {
                    raised = Some(now);
                }
            }
            (s.take_samples(), raised, s.ram)
        };
        let (samples, raised, ram) = play(END);
        assert!(raised.is_some() && samples.iter().any(|&v| v != 0.0));
        for step in [1, 100, 768, 1000] {
            let part = play(step);
            assert!(part.0 == samples && part.2 == ram, "{step}");
            assert_eq!(part.1, raised, "{step}");
        }
    }

    #[test]
    fn keys_are_looked_at_every_other_sample() {
        for early in 1..=2 {
            let after = |writes: &[(u32, u16, u64)]| {
                let mut s = ready();
                pass(&mut s, early);
                for &(reg, v, samples) in writes {
                    s.write(0x1F80_1D00 + reg, v);
                    if samples > 0 {
                        pass(&mut s, samples);
                    }
                }
                [1, 2, 17].map(|v| envelope(&mut s, v) != 0)
            };
            const ON: u32 = 0x88;
            const OFF: u32 = 0x8C;
            // A second write before the look replaces the first, but not in
            // the other half, nor after it.
            assert_eq!(after(&[(ON, 2, 0), (ON, 4, 20)]), [false, true, false]);
            assert_eq!(after(&[(ON, 2, 0), (ON, 0, 20)]), [false; 3]);
            assert_eq!(after(&[(ON, 2, 0), (ON + 2, 2, 20)]), [true, false, true]);
            assert_eq!(after(&[(ON, 2, 3), (ON, 4, 20)]), [true, true, false]);
            // A key-off with the key-on, either way round, is lost.
            assert_eq!(after(&[(ON, 2, 0), (OFF, 2, 20)]), [true, false, false]);
            assert_eq!(after(&[(OFF, 2, 0), (ON, 2, 20)]), [true, false, false]);
            assert_eq!(after(&[(ON, 2, 20), (OFF, 2, 20)]), [false; 3]);
        }
    }

    #[test]
    fn a_voices_level_stays_0_until_its_attack() {
        for early in 1..=2 {
            let mut s = ready();
            pass(&mut s, early);
            s.endx = 1;
            s.write(0x1F80_1D88, 1);
            let mut taken = 0;
            while s.endx & 1 != 0 {
                pass(&mut s, 1);
                taken += 1;
            }
            // The next look, and a sample.
            assert!((2..=3).contains(&taken), "{taken}");
            for _ in 0..3 {
                s.write(0x1F80_1C0C, 0x4000);
                pass(&mut s, 1);
                assert_eq!(envelope(&mut s, 0), 0);
            }
            pass(&mut s, 1);
            assert_ne!(envelope(&mut s, 0), 0);
        }
    }

    #[test]
    fn a_decay_takes_a_step_from_the_top_whatever_its_end() {
        let mut s = ready();
        // The slowest decay, to the highest sustain level, which then holds.
        s.write(0x1F80_1C08, 0x00FF);
        s.write(0x1F80_1C0A, 0x1FC0);
        s.write(0x1F80_1D88, 1);
        until(&mut s, |s| envelope(s, 0) == 0x7FFF);
        until(&mut s, |s| envelope(s, 0) != 0x7FFF);
        pass(&mut s, 100);
        assert_eq!(envelope(&mut s, 0), 0x7FF7);
    }

    #[test]
    fn a_modulated_pitch_is_signed_and_limited_last() {
        assert_eq!(step(0x3FFF, None), 0x3FFF);
        assert_eq!(step(0x8000, None), 0x3FFF);
        // A silent voice leaves it as it is.
        assert_eq!(step(0x1235, Some(0)), 0x1235);
        assert_eq!(step(0x7FFF, Some(-0x4000)), 0x3FFF);
        assert_eq!(step(0x7FFF, Some(-0x6000)), 0x1FFF);
        // The modulator's lowest bit doesn't count.
        assert_eq!(step(0x7FFF, Some(-0x7FFF)), 0);
        // From 8000h on it is negative, and what is left of the product isn't.
        assert_eq!(step(0x8000, Some(0)), 0x3FFF);
        assert_eq!(step(0x8000, Some(0x7FFE)), 2);
        assert_eq!(step(0xC000, Some(-0x7FFE)), 0x3FFF);
    }

    #[test]
    fn samples_decode_as_on_a_console() {
        let decode = |header: u8, first: u8, old: i16, older: i16| {
            let mut ram = [0; 16];
            (ram[0], ram[2]) = (header, first);
            let mut vo = Voice::default();
            [vo.ring[10], vo.ring[11]] = [older, old];
            vo.decode(&ram);
            vo.ring[0]
        };
        // Each term keeps one bit below the result: 60 / 32, and halved.
        assert_eq!(decode(0x1C, 0, 1, 0), 0);
        assert_eq!(decode(0x1C, 0, 2, 0), 1);
        assert_eq!(decode(0x2C, 0, 0, 1), -1);
        assert_eq!(decode(0x2C, 1, 0x7FFF, -0x8000), 0x7FFF);
        // Filters there are none of keep nothing.
        assert_eq!(decode(0x5C, 3, 0x7000, 0x7000), 3);
        // Nor of shifts: all that is left is the sign.
        assert_eq!(decode(0x0D, 7, 0, 0), 0);
        assert_eq!(decode(0x0F, 8, 0, 0), -128);
    }

    #[test]
    fn every_address_the_reverb_uses_interrupts() {
        // The work area's last 8000h bytes; offset n is register n's.
        let reach = |irq: u32, cnt: u16| {
            let mut s = watching(irq);
            s.write(0x1F80_1DAA, 0x8040 | cnt);
            for i in 0..32 {
                s.write(0x1F80_1DC0 + i * 2, 0x100 + i as u16 * 0x10);
            }
            // One step of the reverb, the left side and the right.
            s.reverb_side = 1;
            s.run(s.next_sample, &mut VecDeque::new());
            s.write(0x1F80_1DA2, 0xF000);
            s.run(end(&s, 2), &mut VecDeque::new())
        };
        const BASE: u32 = 0x78000;
        let at = |reg: u32| BASE + 0x800 + reg * 0x80;
        for on in [0, 0x80] {
            // Written (mLSAME, mRAPF2), and read (mLCOMB1, dRDIFF).
            for reg in [10, 29, 12, 25] {
                assert!(reach(at(reg), on), "{reg} {on:x}");
                assert!(!reach(at(reg) + 8, on), "{reg} {on:x}, the next");
            }
            // mLAPF1 - dAPF1.
            assert!(reach(BASE + 26 * 0x80, on));
        }
    }

    #[test]
    fn reverb_switched_off_plays_its_buffer_on() {
        const BASE: usize = 0x78000;
        // With the interrupt off, and on for an address nothing uses.
        for irq in [0, 0x40] {
            let mut s = watching(0x1000);
            s.ram[BASE..].fill(0x20);
            s.write(0x1F80_1DA2, (BASE / 8) as u16);
            // Straight from the buffer: what the second all-pass reads back,
            // 100h bytes on, at full output volume.
            s.write(0x1F80_1DC2, 0xFFE0);
            for reg in [0x1F80_1D80, 0x1F80_1D82, 0x1F80_1D84, 0x1F80_1D86] {
                s.write(reg, 0x3FFF);
            }
            let mut heard = |cnt: u16| {
                s.write(0x1F80_1DAA, 0xC000 | irq | cnt);
                s.take_samples();
                pass(&mut s, 10);
                // The first is from before the change.
                s.take_samples()[4..].iter().any(|&v| v != 0.0)
            };
            assert!(heard(0x80), "{irq:x}");
            assert!(heard(0), "{irq:x}");
            assert!(s.ram[BASE + 0x100..].iter().all(|&b| b == 0x20));
        }
    }

    #[test]
    fn mute_leaves_the_drives_audio() {
        let mut s = Spu::new();
        // Voice 0 loops a loud block, and the drive plays at half volume.
        s.ram[0x1000..0x1010].copy_from_slice(&[0x77; 16]);
        s.ram[0x1000..0x1002].copy_from_slice(&[0, 7]);
        for (reg, v) in [
            (0x1D80, 0x3FFF),
            (0x1D82, 0x3FFF),
            (0x1C00, 0x3FFF),
            (0x1C02, 0x3FFF),
            (0x1C04, 0x1000),
            (0x1C06, 0x1000 / 8),
            (0x1D88, 1),
            (0x1DB0, 0x4000),
            (0x1DB2, 0x4000),
        ] {
            s.write(0x1F80_0000 + reg, v);
        }
        let mut hear = |cnt: u16, cd: i16| {
            s.write(0x1F80_1DAA, cnt);
            s.run(end(&s, 99), &mut { VecDeque::from([(cd, cd); 100]) });
            s.take_samples()[150]
        };
        let voice = hear(0xC001, 0);
        assert!(voice > 0.1, "{voice}");
        // Muted: the drive alone, as loud as before.
        assert_eq!(hear(0x8001, 0), 0.0);
        let cd = hear(0x8001, 8000);
        assert!((cd - 4000.0 / 32768.0).abs() < 0.001, "{cd}");
        // And nothing with the drive's audio off.
        assert_eq!(hear(0x8000, 8000), 0.0);
    }

    #[test]
    fn switching_the_spu_off_ends_its_voices() {
        const ON: u16 = 0xC001;
        const OFF: u16 = 0x4001;
        let mut s = Spu::new();
        // A block that repeats, loud, on voice 1, whose sound is captured.
        s.ram[0x1000..0x1010].copy_from_slice(&[0x77; 16]);
        s.ram[0x1000..0x1002].copy_from_slice(&[0, 7]);
        for (reg, v) in [
            (0x1D80, 0x3FFF),
            (0x1D82, 0x3FFF),
            (0x1C10, 0x3FFF),
            (0x1C12, 0x3FFF),
            (0x1C14, 0x1000),
            (0x1C16, 0x1000 / 8),
            (0x1DB0, 0x4000),
            (0x1DAA, ON),
            (0x1D88, 2),
            // Voice 2's volume sweeps up.
            (0x1C20, 0x8040),
        ] {
            s.write(0x1F80_0000 + reg, v);
        }
        // Voice 1's envelope, and the loudest there is on each side: the
        // right has only the voice, the left the drive too.
        let after = |s: &mut Spu, cnt: u16, key_on: bool, cd: i16| {
            s.write(0x1F80_1DAA, cnt);
            if key_on {
                s.write(0x1F80_1D88, 2);
            }
            s.run(end(s, 600), &mut { VecDeque::from([(cd, 0); 600]) });
            let out = s.take_samples();
            let loudest = |side: usize| {
                let side = out.iter().skip(side).step_by(2);
                side.fold(0f32, |m, v| m.max(v.abs()))
            };
            (s.read(0x1F80_1C1C), loudest(0), loudest(1))
        };
        let (envelope, _, right) = after(&mut s, ON, false, 0);
        assert!(envelope > 0x7000 && right > 0.1, "{envelope:x} {right}");
        let sweep = s.read(0x1F80_1E08);
        // Off: only the drive is heard, but for the first sample. Sweeps go on,
        // and silence is captured.
        s.write(0x1F80_1DAA, OFF);
        pass(&mut s, 1);
        s.take_samples();
        let (envelope, left, right) = after(&mut s, OFF, false, 8000);
        assert_eq!((envelope, right), (0, 0.0));
        assert!((left - 4000.0 / 32768.0).abs() < 0.001, "{left}");
        assert!(s.read(0x1F80_1E08) > sweep);
        assert!(s.ram[0x800..0xC00].iter().all(|&b| b == 0));
        // Nothing comes back, nor a voice keyed on while it was off.
        assert_eq!(after(&mut s, ON, false, 0), (0, 0.0, 0.0));
        assert_eq!(after(&mut s, OFF, true, 0), (0, 0.0, 0.0));
        assert_eq!(after(&mut s, ON, false, 0), (0, 0.0, 0.0));
        let (envelope, _, right) = after(&mut s, ON, true, 0);
        assert!(envelope > 0x7000 && right > 0.1, "{envelope:x} {right}");
    }

    /// Every value the reverb stores, worked out again from what it read
    /// (nugget's tests/spu/reverb-core, which consoles pass).
    #[test]
    fn the_reverb_rounds_as_consoles_do() {
        const BASE: usize = 0x70000;
        const REGION: i32 = 1024;
        const STEPS: i32 = 400;
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as i16
        };
        // In halfwords from the base: each address has a region to itself,
        // and each store one that nothing else reads.
        let spot = |region: i32, at: i32| region * REGION + at * 4;
        let same = [spot(0, 8), spot(1, 8)];
        let diff = [spot(2, 8), spot(3, 8)];
        let apf1 = [spot(28, 8), spot(29, 8)];
        let apf2 = [spot(30, 8), spot(31, 0)];
        let from_same = [spot(12, 11), spot(13, 11)];
        let from_diff = [spot(19, 14), spot(18, 14)];
        let combs = [
            [spot(8, 9), spot(10, 10), spot(14, 12), spot(16, 13)],
            [spot(9, 9), spot(11, 10), spot(15, 12), spot(17, 13)],
        ];
        let back = [spot(8, 3), spot(12, 5)];
        const LOW: i16 = -0x8000;
        // vIIR, vCOMB1 to 4, vWALL, vAPF1, vAPF2, and how quiet the noise is.
        for ([iir, c1, c2, c3, c4, wall, a1, a2], quiet) in [
            // The library's Hall, and loud enough to clamp.
            (
                [
                    0x6000, 0x5000, 0x4C00, -0x4800, -0x4400, -0x4000, 0x6000, 0x5C00,
                ],
                3,
            ),
            (
                [
                    0x6000, 0x5000, 0x4C00, -0x4800, -0x4400, -0x4000, 0x6000, 0x5C00,
                ],
                0,
            ),
            (
                [
                    0x1235, 0x2467, -0x1655, 0x1CDF, -0x0EDD, 0x3457, 0x1679, -0x2843,
                ],
                2,
            ),
            ([0x7FFF, 1, 1, 1, 1, 1, 1, 1], 0),
            ([LOW; 8], 0),
        ] {
            let mut s = Spu::new();
            for at in s.ram[BASE..].as_chunks_mut::<2>().0 {
                at.copy_from_slice(&(noise() >> quiet).to_le_bytes());
            }
            let mut set = |i: usize, v: i32| s.write(0x1F80_1DC0 + i as u32 * 2, v as u16);
            set(0, back[0] / 4);
            set(1, back[1] / 4);
            for (i, v) in [iir, c1, c2, c3, c4, wall, a1, a2].into_iter().enumerate() {
                set(2 + i, v as i32);
            }
            for side in 0..2 {
                for (i, at) in [
                    (10 + side, same[side]),
                    (12 + side, combs[side][0]),
                    (14 + side, combs[side][1]),
                    (16 + side, from_same[side]),
                    (18 + side, diff[side]),
                    (20 + side, combs[side][2]),
                    (22 + side, combs[side][3]),
                    (25 - side, from_diff[side]),
                    (26 + side, apf1[side]),
                    (28 + side, apf2[side]),
                ] {
                    set(i, at / 4);
                }
            }
            s.write(0x1F80_1DA2, (BASE / 8) as u16);
            s.write(0x1F80_1DAA, 0xC080);
            pass(&mut s, STEPS as u64 * 2);
            let at = |i: i32| {
                let a = BASE + i as usize * 2;
                i16::from_le_bytes([s.ram[a], s.ram[a + 1]]) as i64
            };
            let product = |a: i64, b: i64| (a * b) >> 14;
            let finish = |sum: i64| (sum >> 1).clamp(-0x8000, 0x7FFF);
            let negated = |v: i16| (-(v as i64)).min(0x7FFF);
            let [iir, wall, forward] = [iir, wall, a1].map(i64::from);
            let reflection = |from: i32, to: i32| {
                let old = at(to - 1);
                let kept = match (iir, old) {
                    (-0x8000, -0x8000) => 0,
                    // 2 doesn't fit, and comes out as -2.
                    (-0x8000, _) => -4 * old,
                    _ => product(old, (0x8000 - iir) & !1),
                };
                finish(product(finish(product(at(from), wall)), iir) + kept)
            };
            for side in 0..2 {
                // The first ones are made from what was there before.
                for n in 4..STEPS {
                    let what = format!("{iir:x} {side} {n}");
                    let want = reflection(from_same[side] + n, same[side] + n);
                    assert_eq!(at(same[side] + n), want, "{what}");
                    let want = reflection(from_diff[side] + n, diff[side] + n);
                    assert_eq!(at(diff[side] + n), want, "{what}");
                    let first = at(apf1[side] + n);
                    let back1 = at(apf1[side] - back[0] + n);
                    let back2 = at(apf2[side] - back[1] + n);
                    let mut sum = product(negated(a1), back1);
                    for (tap, c) in combs[side].into_iter().zip([c1, c2, c3, c4]) {
                        sum += product(at(tap + n), c as i64);
                    }
                    assert_eq!(first, finish(sum), "{what}");
                    let sum = product(first, forward) + 2 * back1 + product(negated(a2), back2);
                    assert_eq!(at(apf2[side] + n), finish(sum), "{what}");
                }
            }
        }
    }

    /// Where the reverb reads the very cell it stores to in the same step, it
    /// gets what was there before or after, by the address.
    #[test]
    fn the_reverb_reads_and_stores_in_the_consoles_order() {
        const BASE: usize = 0x70000;
        // All its cells hold 1000h, and one volume is on.
        let stored = |volume: u32, v: u16, address: u32, to: u16, result: usize| {
            let mut s = Spu::new();
            for at in s.ram[BASE..].as_chunks_mut::<2>().0 {
                at.copy_from_slice(&0x1000u16.to_le_bytes());
            }
            let mut set = |i: u32, v: u16| s.write(0x1F80_1DC0 + i * 2, v);
            for i in 10..30 {
                set(i, 0x1000);
            }
            for (i, at) in [(10, 0x100), (18, 0x200), (26, 0x300), (28, 0x400)] {
                set(i, at);
                set(i + 1, at + 0x80);
            }
            set(2, 0x7FFF);
            set(volume, v);
            set(address, to);
            s.write(0x1F80_1DA2, (BASE / 8) as u16);
            s.write(0x1F80_1DAA, 0xC080);
            pass(&mut s, 200);
            let a = BASE + result * 8 + 100;
            i16::from_le_bytes([s.ram[a], s.ram[a + 1]])
        };
        // The first comb is read before the second reflection is stored, which
        // is 0, and the second one after it.
        assert_eq!(stored(3, 0x7FFF, 12, 0x200, 0x300), 0xFFF);
        assert_eq!(stored(4, 0x7FFF, 14, 0x200, 0x300), 0);
        // The second all-pass reads back before the first one is stored:
        // 1000h without its volume, and half of that with it.
        assert_eq!(stored(9, 0x4000, 1, 0x100, 0x400), 0x800);
    }

    #[test]
    fn the_reverb_takes_its_input_while_it_is_off() {
        // What it stores from the sample it is switched on in.
        let stored = |before: u16| {
            let mut s = Spu::new();
            s.reverb_side = 1;
            s.write(0x1F80_1DA2, 0xE000);
            // Straight from the input: vIIR, mLSAME and vLIN.
            for (reg, v) in [(2, 0x7FFF), (10, 0x100), (30, 0x7FFF)] {
                s.write(0x1F80_1DC0 + reg * 2, v);
            }
            s.write(0x1F80_1DAA, 0xC000 | before);
            for _ in 0..100 {
                reverb(&mut s, [0x4000, 0]);
            }
            s.write(0x1F80_1DA2, 0xE000);
            s.write(0x1F80_1DAA, 0xC080);
            reverb(&mut s, [0x4000, 0]);
            let a = 0x7_0000 + 0x100 * 8;
            i16::from_le_bytes([s.ram[a], s.ram[a + 1]])
        };
        assert!(stored(0x80) > 0x3FF0);
        assert_eq!(stored(0), stored(0x80));
    }

    #[test]
    fn loud_reverb_does_not_overflow() {
        let mut s = Spu::new();
        s.reverb_side = 1;
        s.write(0x1F80_1DAA, 0xC080);
        s.write(0x1F80_1DA2, 0x1000); // work area at 8000h
        let mut set = |i: u32, v: u16| s.write(0x1F80_1DC0 + i * 2, v);
        set(2, 0x7FFF); // vIIR
        set(7, 0x7FFF); // vWALL
        set(10, 0x10); // mLSAME
        set(16, 0x20); // dLSAME
        set(30, 0x7FFF); // vLIN
        // Until the filter is full of the input.
        for _ in 0..40 {
            reverb(&mut s, [0x7FFF, 0]);
        }
        s.write(0x1F80_1DA2, 0x1000);
        // The wall as loud as the input, and the last sample its opposite.
        let mut put = |a: usize, v: i16| s.ram[a..a + 2].copy_from_slice(&v.to_le_bytes());
        put(0x8000 + 0x20 * 8, 0x7FFF);
        put(0x8000 + 0x10 * 8 - 2, -0x8000);
        reverb(&mut s, [0x7FFF, 0]);
        let a = 0x8000 + 0x10 * 8;
        let v = i16::from_le_bytes([s.ram[a], s.ram[a + 1]]);
        assert!(v > 0x7FF0, "{v}");
    }

    /// Each side's filters are psx-spx's 39 taps, over every sample of the
    /// input, and over the output with a 0 between one turn and the next.
    #[test]
    fn the_reverbs_filters_are_the_consoles() {
        let mut taps = [0; 39];
        for (i, k) in TAPS.into_iter().enumerate() {
            taps[i * 2] = k as i32;
        }
        taps[19] = 0x4000;
        // Without the bit each product loses, they pass what doesn't change.
        assert_eq!(taps.iter().sum::<i32>(), 0x7FFE);
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as i16
        };
        for side in 0..2 {
            let mut filter = Resampler::default();
            let (mut taken, mut made) = ([0; 39], [0; 39]);
            for n in 0..1000 {
                let turn = n % 2 == side;
                let v = noise();
                taken.copy_within(..38, 1);
                taken[0] = v as i32;
                let sum: i32 = (0..39).map(|i| (taps[i] * taken[i]) >> 14).sum();
                filter.take(turn, v);
                if turn {
                    assert_eq!(filter.input(), clamp16(sum >> 1) as i32, "{n}");
                }
                made.copy_within(..38, 1);
                made[0] = 0;
                if turn {
                    let v = noise();
                    push(&mut filter.made, v);
                    made[0] = v as i32;
                }
                let sum: i32 = (0..39).map(|i| (taps[i] * made[i]) >> 13).sum();
                assert_eq!(filter.output(turn), clamp16(sum >> 1) as i32, "{n}");
            }
        }
    }

    /// The reverb passes what its rate can hold, and none of what it can't:
    /// neither the input's highest tones, folded down, nor its output's,
    /// folded up.
    #[test]
    fn the_reverb_adds_no_tones() {
        // How loud a tone of `hz` leaves a reverb that is one plain echo, and
        // its mirror image about 11 kHz.
        let through = |hz: f64| {
            let mut s = Spu::new();
            s.write(0x1F80_1DAA, 0xC080);
            s.write(0x1F80_1DA2, 0xE000);
            for (reg, v) in [
                (0, 0x10),    // dAPF1
                (1, 0x10),    // dAPF2
                (2, 0x7FFF),  // vIIR
                (3, 0x7FFF),  // vCOMB1
                (10, 0x100),  // mLSAME
                (11, 0x200),  // mRSAME
                (12, 0x0F0),  // mLCOMB1
                (13, 0x1F0),  // mRCOMB1
                (26, 0x300),  // mLAPF1
                (27, 0x400),  // mRAPF1
                (28, 0x500),  // mLAPF2
                (29, 0x600),  // mRAPF2
                (30, 0x7FFF), // vLIN
                (31, 0x7FFF), // vRIN
            ] {
                s.write(0x1F80_1DC0 + reg * 2, v);
            }
            s.write(0x1F80_1D84, 0x7FFF);
            s.write(0x1F80_1D86, 0x7FFF);
            let turn = |hz: f64, n: usize| n as f64 * hz / 44_100.0 * std::f64::consts::TAU;
            const WARM_UP: usize = 4_410;
            let mut sums = [[(0.0, 0.0); 2]; 2];
            for n in 0..WARM_UP * 3 {
                let v = (turn(hz, n).sin() * 10_000.0) as i32;
                reverb(&mut s, [v, v]);
                if n < WARM_UP {
                    continue;
                }
                for (k, f) in [hz, 22_050.0 - hz].into_iter().enumerate() {
                    for (sum, out) in sums[k].iter_mut().zip(s.reverb_out) {
                        let (sin, cos) = turn(f, n).sin_cos();
                        sum.0 += out as f64 / 2.0 * sin / 1e4 / WARM_UP as f64;
                        sum.1 += out as f64 / 2.0 * cos / 1e4 / WARM_UP as f64;
                    }
                }
            }
            sums.map(|sides| sides.map(|(a, b): (f64, f64)| a.hypot(b)))
        };
        for (hz, passes) in [
            (1_000.0, true),
            (5_000.0, true),
            (8_000.0, true),
            (14_000.0, false),
            (17_000.0, false),
            (21_000.0, false),
        ] {
            let [tone, image] = through(hz);
            for side in 0..2 {
                let (tone, image) = (tone[side], image[side]);
                assert!(image < 0.02, "{hz}: {image} of its image");
                let right = if passes { tone > 0.95 } else { tone < 0.02 };
                assert!(right, "{hz}: {tone}");
            }
        }
    }

    /// An SPU, on, with voice 0 on a sample at 1000h whose blocks have
    /// these flags, and whose attack takes its first step in the next sample.
    fn playing(flags: &[u8], pitch: u16) -> Spu {
        let mut s = Spu::new();
        for (block, &flags) in s.ram[0x1000..]
            .as_chunks_mut::<16>()
            .0
            .iter_mut()
            .zip(flags)
        {
            *block = [0x77; 16];
            [block[0], block[1]] = [0, flags];
        }
        s.write(0x1F80_1DAA, 0xC000);
        s.write(0x1F80_1C04, pitch);
        s.write(0x1F80_1C06, 0x1000 / 8);
        s.write(0x1F80_1C0E, 0x3000 / 8);
        s.write(0x1F80_1D88, 1);
        while envelope(&mut s, 0) == 0 {
            pass(&mut s, 1);
        }
        s
    }

    /// Samples until `done`.
    fn until(s: &mut Spu, done: impl Fn(&mut Spu) -> bool) -> u32 {
        let mut n = 0;
        while !done(s) {
            pass(s, 1);
            n += 1;
            assert!(n < 100_000, "never");
        }
        n
    }

    /// When a voice reads halfword `n` of its note, in samples from the
    /// attack's first step.
    fn read_of(n: u32, pitch: u16) -> u32 {
        ((4 * n - 8) * 0x1000).div_ceil(pitch as u32) - 1
    }

    #[test]
    fn a_voice_reads_four_samples_at_a_time_ahead() {
        for pitch in [0x100, 0x400, 0x1000, 0x2000] {
            // The second block's header is read with its first samples.
            let mut s = playing(&[0, 4, 0, 3], pitch);
            let at = until(&mut s, |s| s.read(0x1F80_1C0E) == 0x1010 / 8);
            assert_eq!(at, read_of(7, pitch), "{pitch:x}");
            // An end shows a sample after the block's last ones are read, and
            // without a repeat the voice is silent at once.
            let mut s = playing(&[0, 4, 0, 3], pitch);
            let at = until(&mut s, |s| s.endx & 1 != 0);
            assert_eq!(at, read_of(27, pitch) + 1, "{pitch:x}");
            assert_ne!(envelope(&mut s, 0), 0);
            let mut s = playing(&[0, 4, 0, 1], pitch);
            let at = until(&mut s, |s| envelope(s, 0) == 0);
            assert_eq!(at, read_of(27, pitch), "{pitch:x}");
            // The interrupt does too: at a header, and in the middle.
            for (irq, n) in [(0x1010, 7), (0x1018, 10), (0x1020, 14)] {
                let mut s = playing(&[0, 4, 0, 3], pitch);
                s.write(0x1F80_1DA4, irq / 8);
                s.write(0x1F80_1DAA, 0xC040);
                let at = until(&mut s, |s| s.stat_irq);
                assert_eq!(at, read_of(n, pitch) + 1, "{pitch:x} {irq:x}");
            }
        }
    }

    #[test]
    fn an_interrupt_comes_again_while_the_block_plays() {
        // How long after the first the interrupt still comes, enabled again.
        let lasts = |irq: u16| {
            let mut s = playing(&[0, 0, 0, 3], 0x100);
            s.write(0x1F80_1DA4, irq / 8);
            s.write(0x1F80_1DAA, 0xC040);
            until(&mut s, |s| s.stat_irq);
            let mut n = 0;
            loop {
                s.write(0x1F80_1DAA, 0xC000);
                s.write(0x1F80_1DAA, 0xC040);
                pass(&mut s, 1);
                if !s.voices[0].hit {
                    return n;
                }
                n += 1;
            }
        };
        // 28 samples and 4 of them, each 16 of the SPU's.
        assert_eq!([lasts(0x1010), lasts(0x1018)], [446, 62]);
    }

    #[test]
    fn a_silent_voice_reads_on() {
        // Released, or at an end without a repeat.
        for end in [3, 1] {
            let mut s = playing(&[4, 0, 0, end], 0x1000);
            if end == 3 {
                s.write(0x1F80_1D8C, 1);
            }
            until(&mut s, |s| envelope(s, 0) == 0);
            // Then it goes on where it repeats.
            s.write(0x1F80_1C0E, 0x1010 / 8);
            pass(&mut s, 200);
            let mut lap = |pitch: u16| {
                s.write(0x1F80_1C04, pitch);
                s.write(0x1F80_1D9C, 0);
                until(&mut s, |s| s.endx & 1 != 0);
                s.write(0x1F80_1D9C, 0);
                until(&mut s, |s| s.endx & 1 != 0)
            };
            assert_eq!([lap(0x1000), lap(0x2000)], [84, 42], "{end}");
            // Only a pitch of 0 stops it.
            s.write(0x1F80_1C04, 0);
            s.write(0x1F80_1D9C, 0);
            pass(&mut s, 1000);
            assert_eq!(s.endx & 1, 0);
        }
    }

    #[test]
    fn a_write_clears_the_end_flags() {
        for v in [0, 0xFFFF] {
            let mut s = Spu::new();
            s.endx = 0xAA_5555;
            s.write(0x1F80_1D9C, v);
            assert_eq!(s.endx, 0xAA_0000);
            s.write(0x1F80_1D9E, v);
            assert_eq!(s.endx, 0);
        }
    }

    #[test]
    fn three_reads_of_the_first_header_set_the_repeat_address() {
        const REPEAT: u32 = 0x1F80_1C0E;
        let mut s = playing(&[4, 0, 4, 3], 0x1000);
        // Written before the key-on, it is replaced, and then again.
        s.write(REPEAT, 0x600);
        s.write(0x1F80_1D88, 1);
        let mut replaced = 0;
        for _ in 0..10 {
            pass(&mut s, 1);
            if s.read(REPEAT) != 0x600 {
                assert_eq!(s.read(REPEAT), 0x1000 / 8);
                replaced += 1;
                s.write(REPEAT, 0x600);
            }
        }
        assert_eq!(replaced, 3);
        // Then it holds, past the third block too.
        pass(&mut s, 70);
        assert_eq!(s.read(REPEAT), 0x600);
    }

    #[test]
    fn a_new_note_goes_on_from_what_the_last_one_left() {
        // A note whose filter repeats the last sample, after one that loops
        // on a loud block, or after nothing.
        let first = |before: bool| {
            let mut s = ready();
            s.ram[0x2000..0x2010].fill(0);
            [s.ram[0x2000], s.ram[0x2001]] = [0x1C, 3];
            s.ram[0x1000] = 0;
            if before {
                s.write(0x1F80_1D88, 1);
                pass(&mut s, 100);
            }
            s.write(0x1F80_1C06, 0x2000 / 8);
            s.write(0x1F80_1D88, 1);
            pass(&mut s, 5);
            s.voices[0].ring[0]
        };
        assert_eq!(first(false), 0);
        assert_eq!(first(true), 0x7000 / 64 * 60);
    }

    #[test]
    fn a_voice_can_go_to_the_middle_of_a_block() {
        let mut s = playing(&[0, 3, 0, 0], 0x1000);
        // Block 2 has louder samples, but for its middle, whose header takes
        // them from the samples before.
        s.ram[0x1022..0x1030].fill(0x11);
        [s.ram[0x1028], s.ram[0x1029]] = [0x1C, 4];
        s.write(0x1F80_1C0E, 0x1028 / 8);
        // The last read of block 1, then the jump.
        until(&mut s, |s| s.voices[0].block == 0x1020);
        let vo = s.voices[0];
        assert_eq!((vo.groups, vo.left), (5, 7));
        let last = |n: usize| vo.ring[(vo.next + 12 - n) % 12] as i32;
        assert_eq!(last(4), ((last(5) * 60) >> 6) + 1);
        // Two groups later it goes on with the next block.
        pass(&mut s, 8);
        assert_eq!((s.voices[0].block, s.voices[0].groups), (0x1020, 7));
        pass(&mut s, 4);
        assert_eq!((s.voices[0].block, s.voices[0].groups), (0x1030, 1));
        // The address reads back as written.
        assert_eq!(s.read(0x1F80_1C0E), 0x1028 / 8);
        // A start there is the same.
        s.write(0x1F80_1C06, 0x1028 / 8);
        s.write(0x1F80_1D88, 1);
        until(&mut s, |s| s.voices[0].starting == 1);
        assert_eq!((s.voices[0].block, s.voices[0].groups), (0x1020, 6));
    }

    /// The levels sweep `reg` goes through from `level`, a sample each.
    fn sweep(reg: u16, level: i32, samples: u32) -> Vec<i32> {
        let mut v = Volume { reg, level };
        (0..samples)
            .map(|clock| {
                v.tick(clock);
                v.level
            })
            .collect()
    }

    const DOWN: u16 = 1 << 13;
    const EXPONENTIAL: u16 = 1 << 14;
    const NEGATIVE: u16 = 1 << 12;

    #[test]
    fn sweeps_volume() {
        let fixed = |v| sweep(v, 0x1234, 1)[0];
        assert_eq!([fixed(0x2000), fixed(0x6000)], [0x4000, -0x4000]);
        // Linear, shift 0 and step -8: 8 << 11 a sample. The last step may go
        // past zero, for a sample.
        let levels = sweep(0x8000 | DOWN, 0x5000, 4);
        assert_eq!(levels, [0x1000, -0x3000, 0, 0]);
        // Shift 12 takes a step every other sample, 13 every fourth.
        assert_eq!(sweep(0x8000 | 12 << 2, 0, 4), [0, 7, 7, 14]);
        assert_eq!(sweep(0x8000 | 13 << 2, 0, 8), [0, 0, 7, 7, 7, 7, 14, 14]);
        // Negative phase increases towards -8000h.
        let levels = sweep(0x8000 | NEGATIVE, -0x7000, 2);
        assert_eq!(levels, [-0x8000; 2]);
        // An exponential decrease doesn't mind the phase, and stops short of 0.
        let levels = sweep(0x8000 | DOWN | EXPONENTIAL | NEGATIVE | 44, -0x4000, 40_000);
        assert_eq!((levels[0], levels[39_999]), (-0x4000 + 4, -0xFFF));
        // Every rate bit set never moves, but still ends past zero.
        assert_eq!(
            sweep(0x8000 | DOWN | 0x7F, 0x4000, 0x1_0000)[0xFFFF],
            0x4000
        );
        assert_eq!(sweep(0x8000 | DOWN | 0x7F, -1, 1), [0]);
    }

    #[test]
    fn slow_rises_wrap_near_the_top() {
        let steps = |shift: u16, level: i32| {
            let levels = sweep(0x8000 | EXPONENTIAL | shift << 2, level, 0x1_0000);
            (levels[0xFFFF] - level) / 7
        };
        // Nothing is slower than every 8000h samples. Beyond 6000h, on either
        // side of zero, the shift is 2 more, and 30 and 31 become 16 and 17.
        assert_eq!([20, 26, 31].map(|s| steps(s, 0)), [128, 2, 2]);
        assert_eq!([18, 29].map(|s| steps(s, 0x6000)), [128, 2]);
        assert_eq!(steps(18, -0x7000), 128);
        assert_eq!([30, 31].map(|s| steps(s, 0x6000)), [1170, 1024]);
    }

    #[test]
    fn a_sweep_goes_on_from_the_level_of_the_last_sample() {
        let mut s = Spu::new();
        s.write(0x1F80_1D80, 0x1000);
        pass(&mut s, 1);
        assert_eq!(s.read(0x1F80_1DB8), 0x2000);
        // The fixed level between is never taken.
        s.write(0x1F80_1D80, 0x3000);
        s.write(0x1F80_1D80, 0x807F);
        pass(&mut s, 1);
        assert_eq!(s.read(0x1F80_1DB8), 0x2000);
    }

    #[test]
    fn envelopes_and_sweeps_step_together() {
        // Two voices, keyed on at different times, and a sweep, all with a
        // step every 64 samples.
        for apart in [1, 20, 33] {
            let mut s = ready();
            for v in [0, 1] {
                s.write(0x1F80_1C08 + v * 16, 17 << 10);
            }
            s.write(0x1F80_1D88, 1);
            pass(&mut s, 10 + apart);
            s.write(0x1F80_1D88, 2);
            pass(&mut s, 10);
            s.write(0x1F80_1D80, 0x8000 | 17 << 2);
            let levels = |s: &mut Spu| [envelope(s, 0), envelope(s, 1), s.read(0x1F80_1DB8)];
            for _ in 0..300 {
                let before = levels(&mut s);
                pass(&mut s, 1);
                let now = levels(&mut s);
                let moved = [0, 1, 2].map(|i| now[i] != before[i]);
                assert!(moved == [false; 3] || moved == [true; 3], "{apart}");
            }
        }
    }

    #[test]
    fn a_level_written_goes_on_in_its_phase() {
        const LEVEL: u32 = 0x1F80_1C0C;
        let mut s = playing(&[4, 3], 0x1000);
        // Decay at its slowest, to half: the sustain level is only compared
        // with four bits of the level, and the sustain rises slowly.
        s.write(0x1F80_1C08, 0x00F8);
        s.write(0x1F80_1C0A, 14 << 8);
        until(&mut s, |s| envelope(s, 0) == 0x7FF7);
        for (from, next) in [(0x4FFF, 0x4FFA), (0x47FF, 0x4806), (0x9000, 0x9007)] {
            s.voices[0].phase = Phase::Decay;
            s.write(LEVEL, from);
            until(&mut s, |s| envelope(s, 0) != from);
            assert_eq!(envelope(&mut s, 0), next, "{from:x}");
        }
        // Released, it falls again from a level written after it ended.
        s.write(0x1F80_1C0A, 12);
        s.write(0x1F80_1D8C, 1);
        for _ in 0..2 {
            until(&mut s, |s| envelope(s, 0) == 0);
            pass(&mut s, 10);
            assert_eq!(envelope(&mut s, 0), 0);
            s.write(LEVEL, 0x100);
            pass(&mut s, 2);
            assert_eq!(envelope(&mut s, 0), 0xF8);
        }
        // Not once the SPU has been off, or its sample has ended.
        for end in [false, true] {
            let mut s = playing(&[if end { 1 } else { 3 }], 0x1000);
            if end {
                pass(&mut s, 30);
            } else {
                s.write(0x1F80_1DAA, 0x4000);
                pass(&mut s, 1);
                s.write(0x1F80_1DAA, 0xC000);
            }
            s.write(LEVEL, 0x100);
            pass(&mut s, 1);
            assert_eq!(envelope(&mut s, 0), 0, "{end}");
        }
    }

    #[test]
    fn interpolation_is_normalised() {
        for i in 0..256 {
            let sum: i32 = [i, 0xFF - i, 0x100 + i, 0x1FF - i]
                .iter()
                .map(|&k| GAUSS[k] as i32)
                .sum();
            assert!((0x7F7F..=0x7F81).contains(&sum), "{i}: {sum:#x}");
        }
    }
}
