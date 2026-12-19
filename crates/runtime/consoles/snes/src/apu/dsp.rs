//! The sound unit's DSP: eight voices playing BRR-compressed samples from
//! the SPC700's RAM, with envelopes, noise, pitch modulation and an echo
//! with an 8-tap FIR filter, mixed to 16-bit stereo at 32 kHz.
//!
//! [`Dsp::sample`] produces one stereo sample from the registers and RAM as
//! they are at that moment. The chip itself spreads a sample's work over 32
//! clock ticks; here a register write takes effect on the next whole sample.

/// Per-voice registers (`$x0-$x9`), as offsets from the voice's base.
const VOL_L: usize = 0;
const VOL_R: usize = 1;
const PITCH_L: usize = 2;
const PITCH_H: usize = 3;
const SRCN: usize = 4;
const ADSR1: usize = 5;
const ADSR2: usize = 6;
const GAIN: usize = 7;
const ENVX: usize = 8;
const OUTX: usize = 9;

/// Global registers.
const MVOL_L: usize = 0x0C;
const MVOL_R: usize = 0x1C;
const EVOL_L: usize = 0x2C;
const EVOL_R: usize = 0x3C;
const KON: usize = 0x4C;
const KOFF: usize = 0x5C;
const FLG: usize = 0x6C;
const ENDX: usize = 0x7C;
const EFB: usize = 0x0D;
const PMON: usize = 0x2D;
const NON: usize = 0x3D;
const EON: usize = 0x4D;
const DIR: usize = 0x5D;
const ESA: usize = 0x6D;
const EDL: usize = 0x7D;
/// The first FIR coefficient; the rest follow at `$1F`, `$2F`, ...
const FIR: usize = 0x0F;

/// FLG bits.
const FLG_RESET: u8 = 0x80;
const FLG_MUTE: u8 = 0x40;
const FLG_ECHO_OFF: u8 = 0x20;

/// Decoded samples kept per voice: three BRR groups of four.
const BUF: usize = 12;
/// Samples a voice takes to start after key-on.
const KON_DELAY: u8 = 5;
/// The envelope and noise rates divide one shared counter of this period.
const COUNTER_RANGE: u32 = 2048 * 5 * 3;

/// `e^-x` for `x >= 0`, from basic arithmetic only so it can run at compile
/// time and gives the same bits everywhere.
const fn exp_neg(x: f64) -> f64 {
    // e^-x = (e^(-x/1024))^1024, with a short series for the small power.
    let y = x / 1024.0;
    let (mut term, mut sum) = (1.0, 1.0);
    let mut n = 1;
    while n <= 8 {
        term = term * -y / n as f64;
        sum += term;
        n += 1;
    }
    let mut i = 0;
    while i < 10 {
        sum *= sum;
        i += 1;
    }
    sum
}

/// The interpolation kernel: 512 steps covering two samples' distance from
/// its peak (the last entry) to its edge (the first).
///
/// This is an approximation of the chip's ROM table, not a copy: a gaussian
/// bell lowered to reach zero at the edge, with the chip's peak value, and
/// a width chosen so that the four taps used for a sample sum to about 2048
/// (unity gain) as the chip's do.
const fn gauss_table() -> [i16; 512] {
    const PEAK: f64 = 1305.0;
    /// Twice the bell's variance, in samples squared.
    const SPREAD: f64 = 2.0 * 0.403;
    let edge = exp_neg(4.0 / SPREAD);
    let mut table = [0i16; 512];
    let mut i = 0;
    while i < 512 {
        let d = (511.5 - i as f64) / 256.0;
        let g = (exp_neg(d * d / SPREAD) - edge) / (1.0 - edge);
        if g > 0.0 {
            table[i] = (PEAK * g + 0.5) as i16;
        }
        i += 1;
    }
    table
}

static GAUSS: [i16; 512] = gauss_table();

/// How many samples apart rate `r` (1-31) fires: 2048, 1536, 1280, then
/// halving every three rates, down to every sample.
const fn rate_period(r: usize) -> u32 {
    if r == 31 {
        return 1;
    }
    [2048, 1536, 1280][(r - 1) % 3] >> ((r - 1) / 3)
}

/// The phase of rate `r` within the shared counter.
const fn rate_offset(r: usize) -> u32 {
    [0, 1040, 536][(r - 1) % 3]
}

fn clamp16(v: i32) -> i32 {
    v.clamp(-0x8000, 0x7FFF)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EnvMode {
    Release,
    Attack,
    Decay,
    Sustain,
}

#[derive(Clone, Debug)]
struct Voice {
    /// The last decoded samples, a ring; `buf_pos` is the oldest.
    buf: [i32; BUF],
    buf_pos: usize,
    /// Position within the buffered samples: 12 fraction bits.
    interp_pos: i32,
    /// The BRR block being decoded, and the next byte within it (1-8).
    brr_addr: u16,
    brr_offset: u16,
    /// Samples left of the key-on delay.
    kon_delay: u8,
    mode: EnvMode,
    /// The envelope level, 0-`$7FF`.
    env: i32,
    /// The level before clamping, which bends the "bent line" gain mode.
    hidden_env: i32,
}

impl Voice {
    fn new() -> Self {
        Voice {
            buf: [0; BUF],
            buf_pos: 0,
            interp_pos: 0,
            brr_addr: 0,
            brr_offset: 1,
            kon_delay: 0,
            mode: EnvMode::Release,
            env: 0,
            hidden_env: 0,
        }
    }

    /// The sample at `interp_pos`, from the four buffered samples around it.
    fn interpolate(&self) -> i32 {
        let offset = (self.interp_pos >> 4 & 0xFF) as usize;
        let first = self.buf_pos + (self.interp_pos >> 12) as usize;
        let tap = |k: usize, g: usize| (GAUSS[g] as i32 * self.buf[(first + k) % BUF]) >> 11;
        let out = tap(0, 255 - offset) + tap(1, 511 - offset) + tap(2, 256 + offset);
        // The chip's sum of the first three taps wraps at 16 bits.
        let out = out as i16 as i32 + tap(3, offset);
        clamp16(out) & !1
    }

    /// Decode the four samples in `nybbles` (a BRR block's next two bytes).
    fn decode(&mut self, header: u8, mut nybbles: u16) {
        let shift = (header >> 4) as u32;
        let filter = header & 0x0C;
        for _ in 0..4 {
            let mut s = (nybbles as i16 >> 12) as i32;
            nybbles <<= 4;
            s = if shift <= 12 {
                (s << shift) >> 1
            } else {
                // Shifts above 12 leave only the sign.
                if s < 0 { -0x800 } else { 0 }
            };
            let p1 = self.buf[(self.buf_pos + BUF - 1) % BUF];
            let p2 = self.buf[(self.buf_pos + BUF - 2) % BUF] >> 1;
            match filter {
                0x04 => s += (p1 >> 1) + (-p1 >> 5),
                0x08 => s += p1 - p2 + (p2 >> 4) + ((p1 * -3) >> 6),
                0x0C => s += p1 - p2 + ((p1 * -13) >> 7) + ((p2 * 3) >> 4),
                _ => {}
            }
            self.buf[self.buf_pos] = (clamp16(s) * 2) as i16 as i32;
            self.buf_pos = (self.buf_pos + 1) % BUF;
        }
    }
}

/// The DSP's registers and voices.
#[derive(Clone, Debug)]
pub struct Dsp {
    regs: [u8; 128],
    voices: [Voice; 8],
    /// Key-on and key-off are looked at every other sample.
    every_other: bool,
    /// Voices keyed on at the last look, and those written to KON since.
    kon: u8,
    new_kon: u8,
    koff: u8,
    /// The counter every envelope and noise rate divides.
    counter: u32,
    noise: i32,
    /// The echo buffer's last eight samples (halved), a ring; `echo_hist_pos`
    /// is the newest.
    echo_hist: [[i32; 2]; 8],
    echo_hist_pos: usize,
    /// Where in the echo buffer the next sample goes, and the buffer's
    /// length in bytes (taken from EDL each time round).
    echo_offset: u32,
    echo_length: u32,
}

impl Dsp {
    /// The DSP after power-on: silent, muted, echo writes off.
    pub fn new() -> Self {
        let mut regs = [0; 128];
        regs[FLG] = FLG_RESET | FLG_MUTE | FLG_ECHO_OFF;
        Dsp {
            regs,
            voices: std::array::from_fn(|_| Voice::new()),
            every_other: true,
            kon: 0,
            new_kon: 0,
            koff: 0,
            counter: 0,
            noise: 0x4000,
            echo_hist: [[0; 2]; 8],
            echo_hist_pos: 0,
            echo_offset: 0,
            echo_length: 0,
        }
    }

    /// Read register `addr` (`$00-$7F`; the upper half mirrors it).
    pub fn read(&self, addr: u8) -> u8 {
        self.regs[addr as usize & 0x7F]
    }

    /// Write register `addr` (`$00-$7F`).
    pub fn write(&mut self, addr: u8, v: u8) {
        let addr = addr as usize & 0x7F;
        self.regs[addr] = v;
        match addr {
            KON => self.new_kon = v,
            // Any write clears the end flags.
            ENDX => self.regs[ENDX] = 0,
            _ => {}
        }
    }

    /// Whether envelope or noise rate `rate` fires on this sample.
    fn fires(&self, rate: usize) -> bool {
        rate != 0 && (self.counter + rate_offset(rate)).is_multiple_of(rate_period(rate))
    }

    fn signed(&self, reg: usize) -> i32 {
        self.regs[reg] as i8 as i32
    }

    /// Advance voice `i`'s envelope by one sample.
    fn run_envelope(&mut self, i: usize) {
        let base = i << 4;
        let adsr1 = self.regs[base + ADSR1];
        let v = &self.voices[i];
        let mut env = v.env;
        if v.mode == EnvMode::Release {
            self.voices[i].env = (env - 8).max(0);
            return;
        }
        let rate;
        let mut env_data = self.regs[base + ADSR2];
        if adsr1 & 0x80 != 0 {
            if v.mode == EnvMode::Attack {
                rate = (adsr1 as usize & 0x0F) * 2 + 1;
                env += if rate < 31 { 0x20 } else { 0x400 };
            } else {
                env -= 1;
                env -= env >> 8;
                rate = if v.mode == EnvMode::Decay {
                    (adsr1 as usize >> 3 & 0x0E) + 0x10
                } else {
                    env_data as usize & 0x1F
                };
            }
        } else {
            env_data = self.regs[base + GAIN];
            let mode = env_data >> 5;
            if mode < 4 {
                // Direct: the level itself.
                env = env_data as i32 * 0x10;
                rate = 31;
            } else {
                rate = env_data as usize & 0x1F;
                match mode {
                    4 => env -= 0x20,
                    5 => {
                        env -= 1;
                        env -= env >> 8;
                    }
                    // Linear increase; the bent line slows above three quarters.
                    7 if v.hidden_env as u32 >= 0x600 => env += 0x08,
                    _ => env += 0x20,
                }
            }
        }
        let mut mode = v.mode;
        // Decay ends at the sustain level.
        if env >> 8 == (env_data >> 5) as i32 && mode == EnvMode::Decay {
            mode = EnvMode::Sustain;
        }
        let hidden = env;
        if !(0..=0x7FF).contains(&env) {
            env = if env < 0 { 0 } else { 0x7FF };
            if mode == EnvMode::Attack {
                mode = EnvMode::Decay;
            }
        }
        let fires = self.fires(rate);
        let v = &mut self.voices[i];
        v.mode = mode;
        v.hidden_env = hidden;
        if fires {
            v.env = env;
        }
    }

    /// Run voice `i` for one sample; returns its output after the envelope.
    /// `prev` is the previous voice's output, for pitch modulation.
    fn run_voice(&mut self, i: usize, prev: i32, ram: &[u8; 0x10000]) -> i32 {
        let base = i << 4;
        let bit = 1u8 << i;
        let word = |a: u16| ram[a as usize] as u16 | (ram[a.wrapping_add(1) as usize] as u16) << 8;
        let v = &mut self.voices[i];

        // The sample directory: where the sample starts, and where it loops.
        let dir = ((self.regs[DIR] as u16) << 8).wrapping_add((self.regs[base + SRCN] as u16) << 2);
        let next_addr = word(dir.wrapping_add(if v.kon_delay != 0 { 0 } else { 2 }));
        let mut header = ram[v.brr_addr as usize];
        let brr_at = v.brr_addr.wrapping_add(v.brr_offset);

        let mut pitch =
            self.regs[base + PITCH_L] as i32 | (self.regs[base + PITCH_H] as i32 & 0x3F) << 8;
        if i > 0 && self.regs[PMON] & bit != 0 {
            pitch += ((prev >> 5) * pitch) >> 10;
        }
        if v.kon_delay > 0 {
            if v.kon_delay == KON_DELAY {
                v.brr_addr = next_addr;
                v.brr_offset = 1;
                v.buf_pos = 0;
                header = 0;
            }
            v.env = 0;
            v.hidden_env = 0;
            // The first three groups of the sample are decoded before it sounds.
            v.kon_delay -= 1;
            v.interp_pos = if v.kon_delay & 3 != 0 { 0x4000 } else { 0 };
            pitch = 0;
        }

        let mut output = v.interpolate();
        if self.regs[NON] & bit != 0 {
            output = (self.noise * 2) as i16 as i32;
        }
        output = ((output * v.env) >> 11) & !1;
        self.regs[base + ENVX] = (v.env >> 4) as u8;
        self.regs[base + OUTX] = (output >> 8) as u8;

        // Silence at once on a soft reset, or at a sample's end without a loop.
        if self.regs[FLG] & FLG_RESET != 0 || header & 3 == 1 {
            v.mode = EnvMode::Release;
            v.env = 0;
        }
        if self.every_other {
            if self.koff & bit != 0 {
                v.mode = EnvMode::Release;
            }
            if self.kon & bit != 0 {
                v.kon_delay = KON_DELAY;
                v.mode = EnvMode::Attack;
            }
        }
        if v.kon_delay == 0 {
            self.run_envelope(i);
        }

        // Decode the next four samples once the position has moved past four.
        let v = &mut self.voices[i];
        if v.interp_pos >= 0x4000 {
            v.decode(
                header,
                (ram[brr_at as usize] as u16) << 8 | ram[brr_at.wrapping_add(1) as usize] as u16,
            );
            v.brr_offset += 2;
            if v.brr_offset >= 9 {
                v.brr_addr = v.brr_addr.wrapping_add(9);
                if header & 1 != 0 {
                    v.brr_addr = next_addr;
                    self.regs[ENDX] |= bit;
                }
                v.brr_offset = 1;
            }
        }
        v.interp_pos = ((v.interp_pos & 0x3FFF) + pitch).min(0x7FFF);
        if v.kon_delay == KON_DELAY {
            self.regs[ENDX] &= !bit;
        }
        output
    }

    /// Produce the next stereo sample. `ram` is the SPC700's memory, which
    /// holds the samples and the echo buffer.
    pub fn sample(&mut self, ram: &mut [u8; 0x10000]) -> (i16, i16) {
        // Key-on and key-off are taken every other sample; a key-on is
        // dropped once the voices have seen it.
        self.every_other = !self.every_other;
        if self.every_other {
            self.new_kon &= !self.kon;
            self.kon = self.new_kon;
            self.koff = self.regs[KOFF];
        }
        self.counter = self.counter.checked_sub(1).unwrap_or(COUNTER_RANGE - 1);
        if self.fires(self.regs[FLG] as usize & 0x1F) {
            let feedback = (self.noise << 13) ^ (self.noise << 14);
            self.noise = (feedback & 0x4000) ^ (self.noise >> 1);
        }

        let mut main = [0i32; 2];
        let mut echo = [0i32; 2];
        let mut prev = 0;
        for i in 0..8 {
            let output = self.run_voice(i, prev, ram);
            prev = output;
            let base = i << 4;
            for (ch, vol) in [VOL_L, VOL_R].into_iter().enumerate() {
                let amp = (output * self.signed(base + vol)) >> 7;
                main[ch] = clamp16(main[ch] + amp);
                if self.regs[EON] & (1 << i) != 0 {
                    echo[ch] = clamp16(echo[ch] + amp);
                }
            }
        }

        // The echo buffer's oldest sample goes through the FIR filter.
        let at = ((self.regs[ESA] as u32) << 8).wrapping_add(self.echo_offset);
        let cell = |ch: u32| {
            [
                (at + ch * 2) as usize & 0xFFFF,
                (at + ch * 2 + 1) as usize & 0xFFFF,
            ]
        };
        self.echo_hist_pos = (self.echo_hist_pos + 1) & 7;
        self.echo_hist[self.echo_hist_pos] = [0, 1].map(|ch| {
            let [lo, hi] = cell(ch);
            i16::from_le_bytes([ram[lo], ram[hi]]) as i32 >> 1
        });
        let mut out = [0i16; 2];
        for ch in 0..2 {
            // Tap 7 is the newest sample, tap 0 the oldest.
            let tap = |k: usize| {
                let s = self.echo_hist[(self.echo_hist_pos + k + 1) & 7][ch];
                (s * self.signed(FIR + (k << 4))) >> 6
            };
            // All but the last tap are summed with 16-bit wrap-around.
            let sum: i32 = (0..7).map(&tap).sum();
            let echo_in = clamp16(sum as i16 as i32 + tap(7) as i16 as i32) & !1;

            let (mvol, evol) = [(MVOL_L, EVOL_L), (MVOL_R, EVOL_R)][ch];
            let dry = ((main[ch] * self.signed(mvol)) >> 7) as i16 as i32;
            let wet = ((echo_in * self.signed(evol)) >> 7) as i16 as i32;
            out[ch] = clamp16(dry + wet) as i16;

            let feedback = ((echo_in * self.signed(EFB)) >> 7) as i16 as i32;
            let stored = (clamp16(echo[ch] + feedback) & !1) as i16;
            if self.regs[FLG] & FLG_ECHO_OFF == 0 {
                let [lo, hi] = cell(ch as u32);
                [ram[lo], ram[hi]] = stored.to_le_bytes();
            }
        }
        if self.echo_offset == 0 {
            self.echo_length = (self.regs[EDL] as u32 & 0x0F) * 0x800;
        }
        self.echo_offset += 4;
        if self.echo_offset >= self.echo_length {
            self.echo_offset = 0;
        }

        if self.regs[FLG] & FLG_MUTE != 0 {
            out = [0; 2];
        }
        (out[0], out[1])
    }
}

impl Default for Dsp {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ram() -> Box<[u8; 0x10000]> {
        vec![0u8; 0x10000].into_boxed_slice().try_into().unwrap()
    }

    /// RAM with sample 0 at `$0300`: a square wave in two BRR blocks, the
    /// second ending with a loop back to the first.
    fn ram_with_sample() -> Box<[u8; 0x10000]> {
        let mut ram = ram();
        ram[0x200..0x204].copy_from_slice(&[0x00, 0x03, 0x00, 0x03]);
        for (block, header) in [(0x300, 0xB0), (0x309, 0xB3)] {
            ram[block] = header;
            ram[block + 1..block + 5].fill(0x77);
            ram[block + 5..block + 9].fill(0x99);
        }
        ram
    }

    /// A DSP playing sample 0 on voice 0 at full, fixed gain.
    fn playing() -> Dsp {
        let mut dsp = Dsp::new();
        dsp.write(DIR as u8, 0x02);
        dsp.write(VOL_L as u8, 0x7F);
        dsp.write(VOL_R as u8, 0x40);
        dsp.write(PITCH_H as u8, 0x10);
        dsp.write(GAIN as u8, 0x7F);
        dsp.write(MVOL_L as u8, 0x7F);
        dsp.write(MVOL_R as u8, 0x7F);
        dsp.write(FLG as u8, FLG_ECHO_OFF);
        dsp.write(KON as u8, 1);
        dsp
    }

    #[test]
    fn kernel_has_unity_gain() {
        assert_eq!((GAUSS[0], GAUSS[511]), (0, 1305));
        assert!(GAUSS.windows(2).all(|w| w[0] <= w[1]));
        for o in 0..256 {
            let sum = GAUSS[255 - o] + GAUSS[511 - o] + GAUSS[256 + o] + GAUSS[o];
            assert!((2040..=2056).contains(&sum), "offset {o}: {sum}");
        }
    }

    #[test]
    fn rates_follow_the_table() {
        let periods: Vec<u32> = (1..=31).map(rate_period).collect();
        assert_eq!(periods[..6], [2048, 1536, 1280, 1024, 768, 640]);
        assert_eq!(periods[25..], [6, 5, 4, 3, 2, 1]);
        // Every rate divides the shared counter's period evenly.
        assert!(periods.iter().all(|p| COUNTER_RANGE.is_multiple_of(*p)));
    }

    #[test]
    fn plays_a_looping_sample() {
        let mut ram = ram_with_sample();
        let mut dsp = playing();
        let out: Vec<(i16, i16)> = (0..400).map(|_| dsp.sample(&mut ram)).collect();
        // Nothing sounds during the key-on delay.
        assert!(out[..5].iter().all(|&s| s == (0, 0)));
        let peak = out.iter().map(|s| s.0.unsigned_abs()).max().unwrap();
        assert!(peak > 0x1000, "peak {peak}");
        // The right side is quieter, and both swing either way.
        let peak_r = out.iter().map(|s| s.1.unsigned_abs()).max().unwrap();
        assert!(peak_r > 0 && peak_r < peak);
        assert!(out.iter().any(|s| s.0 > 0) && out.iter().any(|s| s.0 < 0));
        assert_eq!(dsp.read(ENDX as u8) & 1, 1);
        assert_eq!(dsp.read(ENVX as u8), 0x7F);
        assert_ne!(dsp.read(OUTX as u8), 0);
        // Key-off releases the voice to silence.
        dsp.write(KOFF as u8, 1);
        for _ in 0..600 {
            dsp.sample(&mut ram);
        }
        assert_eq!(dsp.sample(&mut ram), (0, 0));
        assert_eq!(dsp.read(ENVX as u8), 0);
    }

    #[test]
    fn sample_end_without_loop_silences() {
        let mut ram = ram_with_sample();
        ram[0x309] = 0xB1;
        let mut dsp = playing();
        for _ in 0..400 {
            dsp.sample(&mut ram);
        }
        assert_eq!(dsp.sample(&mut ram), (0, 0));
        assert_eq!(dsp.read(ENDX as u8) & 1, 1);
    }

    #[test]
    fn adsr_attacks_then_decays_to_sustain() {
        let mut ram = ram_with_sample();
        let mut dsp = playing();
        // Fastest attack, fastest decay, sustain level 3/8, no sustain decay.
        dsp.write(ADSR1 as u8, 0xFF);
        dsp.write(ADSR2 as u8, 0x40);
        let mut top = 0;
        for _ in 0..40 {
            dsp.sample(&mut ram);
            top = top.max(dsp.read(ENVX as u8));
        }
        assert_eq!(top, 0x7F);
        for _ in 0..2000 {
            dsp.sample(&mut ram);
        }
        assert_eq!(dsp.voices[0].mode, EnvMode::Sustain);
        // The level stops where decay crossed the sustain level, to within
        // the last step the rate counter did not let through.
        assert!((0x2E0..0x320).contains(&dsp.voices[0].env));
    }

    #[test]
    fn noise_replaces_the_sample() {
        let mut ram = ram();
        let mut dsp = playing();
        dsp.write(NON as u8, 1);
        dsp.write(FLG as u8, FLG_ECHO_OFF | 0x1F);
        let out: Vec<i16> = (0..200).map(|_| dsp.sample(&mut ram).0).collect();
        let distinct: std::collections::HashSet<i16> = out.iter().copied().collect();
        assert!(distinct.len() > 50);
    }

    #[test]
    fn echo_is_written_and_fed_back() {
        let mut ram = ram_with_sample();
        let mut dsp = playing();
        dsp.write(FLG as u8, 0);
        dsp.write(MVOL_L as u8, 0);
        dsp.write(MVOL_R as u8, 0);
        dsp.write(EON as u8, 1);
        dsp.write(ESA as u8, 0x80);
        dsp.write(EDL as u8, 1);
        dsp.write(EVOL_L as u8, 0x7F);
        dsp.write(FIR as u8 + 0x70, 0x7F);
        // The buffer is 2048 bytes: 512 samples until the echo comes back.
        let out: Vec<i16> = (0..1200).map(|_| dsp.sample(&mut ram).0).collect();
        assert!(out[..512].iter().all(|&s| s == 0));
        assert!(out[512..].iter().any(|&s| s != 0));
        assert!(ram[0x8000..0x8800].iter().any(|&b| b != 0));
        assert!(ram[0x8800..0x9000].iter().all(|&b| b == 0));
    }

    #[test]
    fn mute_and_reset() {
        let mut ram = ram_with_sample();
        let mut dsp = playing();
        dsp.write(FLG as u8, FLG_ECHO_OFF | FLG_MUTE);
        assert!((0..200).all(|_| dsp.sample(&mut ram) == (0, 0)));
        assert_ne!(dsp.read(OUTX as u8), 0);
        dsp.write(FLG as u8, FLG_ECHO_OFF | FLG_RESET);
        dsp.sample(&mut ram);
        dsp.sample(&mut ram);
        assert_eq!(dsp.read(ENVX as u8), 0);
    }
}
