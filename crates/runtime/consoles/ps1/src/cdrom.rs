//! The CD-ROM controller: commands and their responses, reading sectors,
//! and the drive's audio (CD audio tracks, and XA-ADPCM sound interleaved
//! with data), which goes to the SPU.
//!
//! Responses come as interrupts, one at a time: a new one waits until the
//! CPU has acknowledged the last. Only the newest sector waits: a CPU that
//! falls behind misses the ones before it. Timing is approximate: a fixed delay
//! before each command's first response, and the drive's own times (seeks by
//! distance, changes of speed, stopping) close to those measured on consoles.
//! Games feel these: a drive that is too quick starts a game while the sound
//! of the BIOS still rings.
//!
//! The lid opens to change discs ([`Cdrom::insert`]). Opening it stops the
//! drive and tells the game with an error; the status's lid bit stays up
//! until the game asks for the status with the lid closed. A disc put in
//! spins up before it can be read.

use crate::disc::{self, Disc, DiscInfo, Discs, SECTOR, bcd, from_bcd};
use crate::machine::CLOCK_HZ;
use std::collections::VecDeque;

/// Cycles a sector takes at single speed.
const SECTOR_TIME: u64 = CLOCK_HZ / 75;
/// Cycles before a command's first response.
const ACK_DELAY: u64 = 25_000;
/// Cycles between an interrupt's acknowledgement and the next interrupt, at
/// least. Consoles have a small delay there, in which a request for data still
/// gets the last interrupt's sector (psx-spx); its length is DuckStation's.
const NEXT_IRQ: u64 = 1_000;
/// Stereo samples of drive audio kept for the SPU (a quarter second).
const AUDIO_MAX: usize = 44_100 / 4;
/// How long the lid stays open to change discs: games need to see it open
/// a while (Metal Gear Solid checks for its next disc only after some
/// time), as DuckStation found.
pub const SWAP_TIME: u64 = CLOCK_HZ * 5 / 2;
/// Cycles a stopped disc takes to spin up.
const SPIN_UP: u64 = CLOCK_HZ;
/// Cycles Init takes: at least, and with the disc stopped.
const INIT: u64 = 4_000_000;
const INIT_STOPPED: u64 = CLOCK_HZ * 183 / 100;
/// Cycles a spinning disc takes to reach double speed, and to come back; and
/// from the first change to the end of a second that undoes it, at least.
const SPEED_UP: u64 = CLOCK_HZ * 55 / 100;
const SLOW_DOWN: u64 = CLOCK_HZ * 83 / 100;
const SPEED_AND_BACK: u64 = CLOCK_HZ * 95 / 100;
/// Cycles a seek takes longer when the speed changes under it.
const FIND_AGAIN: u64 = CLOCK_HZ * 16 / 100;
/// Sectors in a minute, and on a full disc.
const MINUTE: u32 = 60 * 75;
const DISC: u64 = 72 * MINUTE as u64;
/// Cycles for a command to find it has nothing to do: pausing an idle
/// drive, or stopping a stopped one.
const NOTHING_TO_DO: u64 = 7_400;

/// Error codes, after a status with its error bit.
const LID_OPENED: u8 = 0x08;
const NOT_READY: u8 = 0x80;
/// The wrong number of parameters, as is said of a MotorOn with it on.
const NOT_NOW: u8 = 0x20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Drive {
    Idle,
    /// Seeking; what to do once there.
    Seeking(After),
    Reading,
    Playing,
}

/// The drive's lid.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lid {
    Closed,
    Open,
    /// Open to change discs: closes on disc `disc` at `at`.
    Swapping {
        at: u64,
        disc: usize,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum After {
    Read,
    Play,
    /// A seek command: answer with a second response. It found its sector by
    /// the header (SeekL), or by the subchannel alone (SeekP).
    Answer {
        header: bool,
    },
}

/// An interrupt waiting to be delivered: its type, response, and for a
/// sector the sector.
struct Irq {
    kind: u8,
    response: Vec<u8>,
    sector: Option<Box<[u8]>>,
}

/// XA-ADPCM decoder state for one channel, plus resampling to 44.1 kHz.
#[derive(Clone, Copy, Default)]
struct XaChannel {
    old: i32,
    older: i32,
    prev: i32,
    /// Position between `prev` and the next input sample, in 1/65536ths.
    phase: u32,
}

pub struct Cdrom {
    index: u8,
    params: VecDeque<u8>,
    response: VecDeque<u8>,
    data: VecDeque<u8>,
    irq_enable: u8,
    irq_flags: u8,
    queue: VecDeque<Irq>,
    /// When the next can be delivered, for a while after an acknowledgement.
    irq_from: Option<u64>,
    /// The command being processed, and when it answers.
    command: Option<(u64, u8, Vec<u8>)>,
    /// A command's second response: when, and its type and bytes.
    second: Option<(u64, u8, Vec<u8>)>,
    /// That is a Stop's, which the next command drops.
    second_drops: bool,
    drive: Drive,
    /// When the drive next needs a look (end of seek, next sector).
    drive_at: u64,
    motor: bool,
    /// When the motor is up to speed, while a disc spins up.
    spin_up: Option<u64>,
    /// When the disc is at the speed last asked for, and when it began to
    /// change.
    speed_at: u64,
    speed_from: u64,
    pub lid: Lid,
    /// The status's lid bit: up from when the lid opens until a Getstat
    /// with it closed.
    lid_bit: bool,
    error: bool,
    mode: u8,
    setloc: Option<u32>,
    /// The sector under the head, or that an idle drive holds it before:
    /// it goes round the turn that ends there, since `held_from`.
    pos: u32,
    held_from: u64,
    /// Decides where in its turn the head lands.
    landing: u32,
    /// The sector the CPU sees (its last data sector), counted.
    sector: Box<[u8]>,
    sector_count: u64,
    /// Which sector the data FIFO was filled from.
    fifo_count: u64,
    /// Header and subheader of the last data sector read, since the head last
    /// moved.
    last_header: Option<[u8; 8]>,
    filter: (u8, u8),
    muted: bool,
    /// CD audio volumes: left to left, left to right, right to right, right to left.
    volume: [u8; 4],
    pending_volume: [u8; 4],
    xa: [XaChannel; 2],
    /// The audio's peak, for play reports: from the right channel when
    /// bit 15 is set, which flips every sector.
    peak: u16,
    pub audio: VecDeque<(i16, i16)>,
    /// The drive needs a sector the host has not supplied yet.
    pub waiting: bool,
    /// Log commands and interrupts to stderr (development).
    pub debug: bool,
}

impl Default for Cdrom {
    fn default() -> Self {
        Self::new()
    }
}

impl Cdrom {
    pub fn new() -> Cdrom {
        Cdrom {
            index: 0,
            params: VecDeque::new(),
            response: VecDeque::new(),
            data: VecDeque::new(),
            irq_enable: 0,
            irq_flags: 0,
            queue: VecDeque::new(),
            irq_from: None,
            command: None,
            second: None,
            second_drops: false,
            drive: Drive::Idle,
            drive_at: u64::MAX,
            motor: true,
            spin_up: None,
            speed_at: 0,
            speed_from: 0,
            lid: Lid::Closed,
            lid_bit: false,
            error: false,
            mode: 0,
            setloc: None,
            pos: 0,
            held_from: 0,
            landing: 1,
            sector: vec![0; SECTOR].into(),
            sector_count: 0,
            fifo_count: 0,
            last_header: None,
            filter: (0, 0),
            muted: false,
            volume: [0x80, 0, 0x80, 0],
            pending_volume: [0x80, 0, 0x80, 0],
            xa: [XaChannel::default(); 2],
            peak: 0,
            audio: VecDeque::new(),
            waiting: false,
            debug: false,
        }
    }

    fn stat(&self) -> u8 {
        let mut s = 0;
        if self.error {
            s |= 1;
        }
        if self.motor {
            s |= 2;
        }
        if self.lid_bit {
            s |= 1 << 4;
        }
        match self.drive {
            Drive::Reading => s |= 1 << 5,
            Drive::Seeking(_) => s |= 1 << 6,
            Drive::Playing => s |= 1 << 7,
            Drive::Idle => {}
        }
        s
    }

    /// The sector a seek under way ends at.
    pub fn seeking_to(&self) -> Option<u32> {
        matches!(self.drive, Drive::Seeking(_)).then_some(self.pos)
    }

    /// Whether the mode is double speed.
    fn double(&self) -> bool {
        self.mode & 0x80 != 0
    }

    fn sector_time(&self) -> u64 {
        if self.double() {
            SECTOR_TIME / 2
        } else {
            SECTOR_TIME
        }
    }

    pub fn next_event(&self) -> u64 {
        let a = self.command.as_ref().map_or(u64::MAX, |c| c.0);
        let b = self.second.as_ref().map_or(u64::MAX, |c| c.0);
        let c = if self.drive == Drive::Idle {
            u64::MAX
        } else {
            self.drive_at
        };
        let d = match self.lid {
            Lid::Swapping { at, .. } => at,
            _ => u64::MAX,
        };
        [a, b, c, d]
            .into_iter()
            .chain(self.spin_up)
            .chain(self.irq_from)
            .fold(u64::MAX, u64::min)
    }

    /// Change the disc at `now`: open the lid and leave it open (`None`),
    /// or put disc `want` in, opening the lid first if it is closed. With
    /// the lid already open it closes at once. Returns whether the
    /// controller interrupts.
    pub fn insert(
        &mut self,
        now: u64,
        want: Option<usize>,
        disc: &mut Option<Disc>,
        discs: &Discs,
    ) -> bool {
        match (self.lid, want) {
            (Lid::Closed, None) => {
                self.lid = Lid::Open;
                self.open_lid(disc)
            }
            (Lid::Closed, Some(n)) => {
                self.lid = Lid::Swapping {
                    at: now + SWAP_TIME,
                    disc: n,
                };
                self.open_lid(disc)
            }
            (Lid::Open | Lid::Swapping { .. }, None) => {
                self.lid = Lid::Open;
                false
            }
            (Lid::Open, Some(n)) => {
                self.close_lid(now, n, disc, discs);
                false
            }
            (Lid::Swapping { at, .. }, Some(n)) => {
                self.lid = Lid::Swapping { at, disc: n };
                false
            }
        }
    }

    /// The lid opens: the disc stops, whatever the drive was doing is
    /// dropped, and the game hears of it.
    fn open_lid(&mut self, disc: &mut Option<Disc>) -> bool {
        *disc = None;
        self.motor = false;
        self.spin_up = None;
        self.lid_bit = true;
        self.drive = Drive::Idle;
        self.drive_at = u64::MAX;
        self.command = None;
        self.second = None;
        self.waiting = false;
        self.queue.retain(|irq| irq.kind == 3);
        self.raise(5, vec![self.stat() | 1, LID_OPENED], None)
    }

    /// The lid closes on disc `n`, which spins up.
    fn close_lid(&mut self, now: u64, n: usize, disc: &mut Option<Disc>, discs: &Discs) {
        self.lid = Lid::Closed;
        *disc = discs.disc(n);
        if disc.is_some() {
            self.spin_up = Some(now + SPIN_UP);
        }
        self.pos = 0;
        self.setloc = None;
        self.last_header = None;
    }

    /// When the disc can be read: now, or once it is up to speed.
    fn ready_at(&self, now: u64) -> u64 {
        now.max(self.spin_up.unwrap_or(0)).max(self.speed_at)
    }

    /// Start the disc if it is stopped.
    fn start_motor(&mut self, now: u64) {
        if !self.motor && self.spin_up.is_none() {
            self.spin_up = Some(now + SPIN_UP);
            self.speed_at = 0;
        }
    }

    /// Set the mode. A spinning disc takes a while to change speed, which
    /// holds up the sectors.
    fn set_mode(&mut self, now: u64, mode: u8) {
        let was_double = self.double();
        self.mode = mode;
        if self.double() == was_double || !self.motor {
            return;
        }
        let change = if self.double() { SPEED_UP } else { SLOW_DOWN };
        if now < self.speed_at {
            self.speed_at = (now + change).max(self.speed_from + SPEED_AND_BACK);
        } else {
            self.speed_from = now;
            self.speed_at = now + change;
        }
        match self.drive {
            Drive::Idle => {}
            Drive::Seeking(_) if self.drive_at < self.speed_at => self.drive_at = self.speed_at,
            Drive::Seeking(_) => self.drive_at += FIND_AGAIN,
            Drive::Reading | Drive::Playing => self.drive_at += change,
        }
    }

    /// Leave the head before `pos`, a turn back, from `at`.
    fn hold(&mut self, at: u64) {
        self.drive = Drive::Idle;
        self.held_from = at;
    }

    /// The sector the head is over.
    fn head(&self, now: u64) -> u32 {
        if !self.motor {
            return 0;
        }
        if self.drive != Drive::Idle {
            return self.pos;
        }
        let turn = turn(self.pos);
        let passed = now.saturating_sub(self.held_from) / self.sector_time();
        self.pos.saturating_sub(turn) + (passed % turn as u64) as u32
    }

    /// Queue an interrupt. Returns whether it interrupts now. A sector (or
    /// play report) takes the place of one still waiting.
    fn raise(&mut self, kind: u8, response: Vec<u8>, sector: Option<Box<[u8]>>) -> bool {
        let irq = Irq {
            kind,
            response,
            sector,
        };
        match self.queue.iter_mut().find(|q| q.kind == 1 && kind == 1) {
            Some(waiting) => *waiting = irq,
            None => self.queue.push_back(irq),
        }
        self.deliver()
    }

    /// Deliver the next queued interrupt, if the last was acknowledged long
    /// enough ago.
    fn deliver(&mut self) -> bool {
        if self.irq_flags & 7 != 0 || self.irq_from.is_some() {
            return false;
        }
        let Some(irq) = self.queue.pop_front() else {
            return false;
        };
        if self.debug {
            eprintln!("cdrom: INT{} {:02x?}", irq.kind, irq.response);
        }
        self.irq_flags = irq.kind;
        self.response = irq.response.into();
        if let Some(s) = irq.sector {
            self.sector = s;
            self.sector_count += 1;
        }
        self.irq_flags & self.irq_enable & 0x1F != 0
    }

    /// Run up to `clock`. Returns whether the controller interrupts.
    pub fn run(&mut self, clock: u64, disc: &mut Option<Disc>, discs: &Discs) -> bool {
        let mut irq = false;
        self.waiting = false;
        loop {
            let next = self.next_event();
            if next > clock {
                break;
            }
            if self.irq_from == Some(next) {
                self.irq_from = None;
                irq |= self.deliver();
            } else if self.command.as_ref().is_some_and(|c| c.0 == next) {
                let (_, cmd, params) = self.command.take().unwrap_or_default();
                irq |= self.execute(next, cmd, &params, disc);
            } else if self.second.as_ref().is_some_and(|c| c.0 == next) {
                let (_, kind, resp) = self.second.take().unwrap_or_default();
                irq |= self.raise(kind, resp, None);
            } else if let Lid::Swapping { at, disc: n } = self.lid
                && at == next
            {
                self.close_lid(next, n, disc, discs);
            } else if self.spin_up == Some(next) {
                self.spin_up = None;
                self.motor = true;
            } else {
                match self.step_drive(next, disc) {
                    Some(i) => irq |= i,
                    None => {
                        self.waiting = true;
                        break;
                    }
                }
            }
        }
        irq
    }

    /// Move the head, starting the disc if it was stopped.
    fn start_seek(&mut self, now: u64, after: After) {
        let target = self.setloc.take().unwrap_or(self.pos);
        let travel = self.travel(self.head(now), target) + self.land();
        self.start_motor(now);
        self.pos = target;
        self.drive = Drive::Seeking(after);
        self.last_header = None;
        // The disc changes speed as the head moves, but not as it starts.
        self.drive_at = match self.spin_up {
            Some(at) => at + travel,
            None => (now + travel).max(self.speed_at),
        };
        // It seeks until the first sector has passed.
        if !matches!(after, After::Answer { .. }) {
            self.drive_at += self.sector_time();
        }
    }

    /// Cycles the head takes from sector `from` to `to`, as measured on
    /// consoles: sectors just ahead come past on their own, those just behind
    /// do after a jump of a turn back, more of those jumps take 50 or 100 ms,
    /// and moving the sled 0.3 to 0.9 seconds.
    fn travel(&self, from: u32, to: u32) -> u64 {
        let turn = turn(from);
        let back = from.saturating_sub(turn);
        let distance = from.abs_diff(to);
        if from < to && distance <= turn {
            return distance.max(2) as u64 * self.sector_time();
        }
        if to <= from && back <= to {
            return (to - back).max(1) as u64 * self.sector_time();
        }
        if distance < 7200 {
            // How far the quicker jumps go: less, further out.
            let minute = (from / MINUTE).min(72);
            let quick = 330 - 270 * (minute * 10_000 / 72).isqrt() / 100;
            return CLOCK_HZ / if distance < quick { 20 } else { 10 };
        }
        CLOCK_HZ * 3 / 10 + CLOCK_HZ * 6 / 10 * distance as u64 / DISC
    }

    /// Cycles until the sector wanted comes round, which differs by about a
    /// sector from seek to seek. Some games retry for good if it never does.
    fn land(&mut self) -> u64 {
        // Marsaglia's xorshift.
        self.landing ^= self.landing << 13;
        self.landing ^= self.landing >> 17;
        self.landing ^= self.landing << 5;
        CLOCK_HZ / 2000 + self.landing as u64 % (CLOCK_HZ / 2000 + self.sector_time())
    }

    /// Cycles a pause takes: the head goes back a turn, and comes round to
    /// where it was.
    fn pausing(&self, now: u64) -> u64 {
        let sector = self.sector_time();
        // Data is held by the subchannel, two sectors ahead of it.
        let ahead = if self.drive == Drive::Reading { 2 } else { 0 };
        let passed = (now + sector).saturating_sub(self.drive_at);
        let round = (turn(self.pos) - ahead) as u64 * sector;
        let least = if self.double() { 1_000_000 } else { 2_000_000 };
        round.saturating_sub(passed).max(least)
    }

    /// Cycles the disc takes to stop: longer the faster it turns, so at its
    /// start, where a turn is short, and at double speed.
    fn stopping(&self) -> u64 {
        let ms = 91 + 318 * 9_000 / turn_1000(self.pos);
        let ms = if self.double() { ms * 1864 / 1000 } else { ms };
        CLOCK_HZ * ms / 1000
    }

    /// The drive's next event. `None` when it waits for a sector.
    fn step_drive(&mut self, now: u64, disc: &mut Option<Disc>) -> Option<bool> {
        match self.drive {
            Drive::Idle => {
                self.drive_at = u64::MAX;
                Some(false)
            }
            Drive::Seeking(after) => {
                if after == (After::Answer { header: true })
                    && let Some(d) = disc
                    && self.pos < d.info.sectors
                    && !d.info.track_at(self.pos).audio
                {
                    self.keep_header(d.sector(self.pos)?);
                }
                match after {
                    After::Read => self.drive = Drive::Reading,
                    After::Play => self.drive = Drive::Playing,
                    // It finds the sector by the subchannel, two before.
                    After::Answer { .. } => {
                        let round = turn(self.pos) as u64 - 2;
                        self.hold(now.saturating_sub(round * self.sector_time()));
                    }
                }
                self.drive_at = now;
                if matches!(after, After::Answer { .. }) {
                    return Some(self.raise(2, vec![self.stat()], None));
                }
                Some(false)
            }
            Drive::Reading | Drive::Playing => {
                let Some(d) = disc.as_mut() else {
                    self.drive = Drive::Idle;
                    return Some(false);
                };
                if self.pos >= d.info.sectors {
                    return Some(self.end_of_disc());
                }
                let at = self.pos;
                let s: Box<[u8]> = d.sector(at)?.into();
                self.pos += 1;
                self.drive_at = now + self.sector_time();
                Some(match self.drive {
                    Drive::Reading => {
                        if !d.info.track_at(at).audio {
                            self.keep_header(&s);
                        }
                        self.read_sector(s)
                    }
                    _ => self.play_sector(&s, at, &d.info),
                })
            }
        }
    }

    fn keep_header(&mut self, s: &[u8]) {
        self.last_header = s[12..].first_chunk().copied();
    }

    /// Sector `s` was read: sound for the drive to play, or data for the CPU.
    /// Returns whether that interrupts.
    fn read_sector(&mut self, s: Box<[u8]>) -> bool {
        let sub = &s[16..20];
        let audio_sector = sub[2] & 0x04 != 0 && s[15] == 2;
        if self.mode & 0x40 != 0 && audio_sector {
            let matches =
                self.mode & 0x08 == 0 || (sub[0] == self.filter.0 && sub[1] == self.filter.1);
            if matches && !self.muted {
                self.decode_xa(&s);
            }
            return false;
        }
        if self.mode & 0x08 != 0 && sub[2] & 0x40 != 0 && audio_sector {
            return false;
        }
        self.raise(1, vec![self.stat()], Some(s))
    }

    /// Play sector `s`, at `lba`. Returns whether that interrupts.
    fn play_sector(&mut self, s: &[u8], lba: u32, disc: &DiscInfo) -> bool {
        let track = disc.track_at(lba);
        let right = self.peak & 0x8000 == 0;
        let mut peak = 0u16;
        if track.audio {
            for f in s.as_chunks::<4>().0 {
                let l = i16::from_le_bytes([f[0], f[1]]);
                let r = i16::from_le_bytes([f[2], f[3]]);
                peak = peak.max(if right { r } else { l }.unsigned_abs().min(0x7FFF));
                if !self.muted {
                    self.push_audio(l as i32, r as i32);
                }
            }
        }
        self.peak = peak | (right as u16) << 15;
        if self.mode & 0x02 != 0 && disc.track_at(lba + 1).number != track.number {
            // Auto-pause at the end of the track.
            self.drive = Drive::Idle;
            return self.raise(4, vec![self.stat()], None);
        }
        // Every tenth sector, the sector's subchannel: its absolute
        // time on frames 0, 20, 40 and 60, its time in the track
        // (seconds flagged with bit 7) on 10, 30, 50 and 70.
        let p = disc.position(lba);
        if self.mode & 0x04 == 0 || !p.absolute.2.is_multiple_of(10) {
            return false;
        }
        let (m, sec, f) = if p.absolute.2.is_multiple_of(20) {
            (p.absolute.0, bcd(p.absolute.1), p.absolute.2)
        } else {
            (p.relative.0, bcd(p.relative.1) | 0x80, p.relative.2)
        };
        let resp = vec![
            self.stat(),
            bcd(p.track),
            bcd(p.index),
            bcd(m),
            sec,
            bcd(f),
            self.peak as u8,
            (self.peak >> 8) as u8,
        ];
        self.raise(1, resp, None)
    }

    /// Reading or playing ran off the end of the disc, which stops it.
    /// Returns whether that interrupts.
    fn end_of_disc(&mut self) -> bool {
        self.drive = Drive::Idle;
        let irq = self.raise(4, vec![self.stat()], None);
        self.motor = false;
        irq
    }

    fn push_audio(&mut self, l: i32, r: i32) {
        let [ll, lr, rr, rl] = self.volume.map(|v| v as i32);
        let out_l = ((l * ll + r * rl) >> 7).clamp(-32768, 32767) as i16;
        let out_r = ((l * lr + r * rr) >> 7).clamp(-32768, 32767) as i16;
        if self.audio.len() >= AUDIO_MAX {
            self.audio.pop_front();
        }
        self.audio.push_back((out_l, out_r));
    }

    /// Decode an XA-ADPCM sector into drive audio.
    fn decode_xa(&mut self, s: &[u8]) {
        const K0: [i32; 4] = [0, 60, 115, 98];
        const K1: [i32; 4] = [0, 0, -52, -55];
        let coding = s[19];
        let stereo = coding & 1 != 0;
        let rate = if coding & 4 != 0 { 18_900 } else { 37_800 };
        let eight = coding & 0x10 != 0;
        let units = if eight { 4 } else { 8 };
        let mut left = Vec::with_capacity(4032);
        let mut right = Vec::with_capacity(2016);
        for portion in 0..18 {
            let p = &s[24 + portion * 128..24 + portion * 128 + 128];
            for u in 0..units {
                let param = p[4 + u];
                let filter = ((param >> 4) & 3) as usize;
                // As the SPU's ADPCM: a sample as the top bits of 16, shifted
                // down by the block's shift (13 to 15 act as 9).
                let shift = match param & 0xF {
                    s @ 0..=12 => s as i32,
                    _ => 9,
                };
                let ch = if stereo { u & 1 } else { 0 };
                let st = &mut self.xa[ch];
                for i in 0..28 {
                    let raw = if eight {
                        ((p[16 + i * 4 + u] as i8 as i32) << 8) >> shift
                    } else {
                        let nib = (p[16 + i * 4 + u / 2] >> ((u & 1) * 4)) & 0xF;
                        (((nib as i32) << 28) >> 16) >> shift
                    };
                    let v = (raw + ((st.old * K0[filter] + st.older * K1[filter] + 32) >> 6))
                        .clamp(-32768, 32767);
                    st.older = st.old;
                    st.old = v;
                    if ch == 0 {
                        left.push(v);
                    } else {
                        right.push(v);
                    }
                }
            }
        }
        // Resample to 44.1 kHz by linear interpolation.
        let step = (rate as u64 * 65536 / 44_100) as u32;
        for (i, &l) in left.iter().enumerate() {
            let r = if stereo {
                right.get(i).copied().unwrap_or(l)
            } else {
                l
            };
            let (pl, pr) = (
                self.xa[0].prev,
                if stereo {
                    self.xa[1].prev
                } else {
                    self.xa[0].prev
                },
            );
            let mut phase = self.xa[0].phase;
            while phase < 65536 {
                let f = phase as i32;
                let ol = pl + (((l - pl) * f) >> 16);
                let or = pr + (((r - pr) * f) >> 16);
                self.push_audio(ol, or);
                phase += step;
            }
            self.xa[0].phase = phase - 65536;
            self.xa[0].prev = l;
            self.xa[1].prev = r;
        }
    }

    /// The command's first response, and what it starts.
    fn execute(&mut self, now: u64, cmd: u8, p: &[u8], disc: &mut Option<Disc>) -> bool {
        let param = |i: usize| p.get(i).copied().unwrap_or(0);
        let stat = self.stat();
        let ack = |s: &mut Self, resp: Vec<u8>| s.raise(3, resp, None);
        if std::mem::take(&mut self.second_drops) {
            self.second = None;
        }
        let later = |s: &mut Self, delay: u64, kind: u8, resp: Vec<u8>| {
            s.second = Some((now + delay, kind, resp));
        };
        // Commands that need a disc fail without one (the lid open).
        let needs_disc = matches!(
            cmd,
            0x03 | 0x06 | 0x07 | 0x11 | 0x13 | 0x14 | 0x15 | 0x16 | 0x1A | 0x1B | 0x1E
        );
        if needs_disc && disc.is_none() {
            return self.raise(5, vec![stat | 1, NOT_READY], None);
        }
        match cmd {
            0x01 => {
                let r = ack(self, vec![stat]);
                if self.lid == Lid::Closed && disc.is_some() {
                    self.lid_bit = false;
                }
                r
            }
            0x02 => {
                let lba =
                    disc::lba_of_msf(from_bcd(param(0)), from_bcd(param(1)), from_bcd(param(2)));
                self.setloc = Some(lba.saturating_sub(disc::LEAD_IN));
                ack(self, vec![stat])
            }
            0x03 => {
                let track = from_bcd(param(0));
                if track > 0
                    && let Some(t) = disc
                        .as_ref()
                        .and_then(|d| d.info.tracks.iter().find(|t| t.number == track))
                {
                    self.setloc = Some(t.start);
                }
                let r = ack(self, vec![stat]);
                self.start_seek(now, After::Play);
                r
            }
            0x04 | 0x05 | 0x0B | 0x0C | 0x0D | 0x0E | 0x1C => {
                match cmd {
                    0x0B => self.muted = true,
                    0x0C => self.muted = false,
                    0x0D => self.filter = (param(0), param(1)),
                    0x0E => self.set_mode(now, param(0)),
                    _ => {}
                }
                ack(self, vec![stat])
            }
            0x06 | 0x1B => {
                let r = ack(self, vec![stat]);
                if self.setloc.is_some() || self.drive != Drive::Reading {
                    self.start_seek(now, After::Read);
                }
                r
            }
            0x07 if self.motor => self.raise(5, vec![stat | 1, NOT_NOW], None),
            0x07 => {
                self.start_motor(now);
                let r = ack(self, vec![stat]);
                let delay = self.ready_at(now) - now + 50_000;
                later(self, delay, 2, vec![self.stat() | 2]);
                r
            }
            0x08 => {
                let was = self.motor || self.spin_up.take().is_some();
                self.drive = Drive::Idle;
                self.last_header = None;
                let r = ack(self, vec![stat]);
                self.motor = false;
                later(
                    self,
                    if was { self.stopping() } else { NOTHING_TO_DO },
                    2,
                    vec![self.stat()],
                );
                self.second_drops = true;
                r
            }
            // Refused until the head is there.
            0x09 if matches!(self.drive, Drive::Seeking(_)) => {
                self.raise(5, vec![stat | 1, NOT_READY], None)
            }
            0x09 => {
                let delay = if self.drive != Drive::Idle {
                    let delay = self.pausing(now);
                    self.hold(now);
                    delay
                } else {
                    NOTHING_TO_DO
                };
                let r = ack(self, vec![stat]);
                later(self, delay, 2, vec![self.stat()]);
                r
            }
            0x0A => {
                // The head goes back to the start of the disc, at single speed.
                let stopped = !self.motor;
                let slowing = if self.double() { SLOW_DOWN } else { 0 };
                let head = self.head(now);
                self.drive = Drive::Idle;
                self.last_header = None;
                self.mode = 0x20;
                self.muted = false;
                let r = ack(self, vec![stat]);
                if disc.is_some() {
                    let delay = if stopped {
                        let at = *self.spin_up.get_or_insert(now + INIT_STOPPED);
                        self.speed_at = 0;
                        at - now
                    } else {
                        let back = if head == 0 {
                            0
                        } else {
                            self.travel(head, 0) + self.land()
                        };
                        let delay = (slowing + back).max(INIT);
                        (self.speed_from, self.speed_at) = (now, now + delay);
                        delay
                    };
                    self.pos = 0;
                    self.hold(now + delay);
                    later(self, delay, 2, vec![self.stat() | 2]);
                } else {
                    later(self, INIT, 5, vec![self.stat() | 1, LID_OPENED]);
                }
                r
            }
            0x0F => ack(self, vec![stat, self.mode, 0, self.filter.0, self.filter.1]),
            0x10 => match self.last_header {
                Some(h) => ack(self, h.to_vec()),
                None => self.raise(5, vec![stat | 1, NOT_READY], None),
            },
            0x11 => {
                // Where the head is: on the sector last read while reading
                // or playing, or where a seek put it.
                let pos = match self.drive {
                    Drive::Reading | Drive::Playing => self.pos.saturating_sub(1),
                    _ => self.pos,
                };
                let Some(d) = disc.as_ref() else {
                    return false;
                };
                let p = d.info.position(pos);
                let ((rm, rs, rf), (am, asec, af)) = (p.relative, p.absolute);
                ack(
                    self,
                    vec![
                        bcd(p.track),
                        bcd(p.index),
                        bcd(rm),
                        bcd(rs),
                        bcd(rf),
                        bcd(am),
                        bcd(asec),
                        bcd(af),
                    ],
                )
            }
            0x12 => {
                let r = ack(self, vec![stat]);
                later(self, 50_000, 2, vec![self.stat()]);
                r
            }
            0x13 => {
                let last = disc
                    .as_ref()
                    .map_or(1, |d| d.info.tracks.last().map_or(1, |t| t.number));
                ack(self, vec![stat, 1, bcd(last)])
            }
            0x14 => {
                let track = from_bcd(param(0));
                let lba = match disc.as_ref() {
                    Some(d) if track == 0 => d.info.sectors,
                    Some(d) => match d.info.tracks.iter().find(|t| t.number == track) {
                        Some(t) => t.start,
                        None => return self.raise(5, vec![stat | 1, 0x10], None),
                    },
                    None => 0,
                };
                let (m, s, _) = disc::msf(lba);
                ack(self, vec![stat, bcd(m), bcd(s)])
            }
            0x15 | 0x16 => {
                let r = ack(self, vec![stat]);
                self.start_seek(
                    now,
                    After::Answer {
                        header: cmd == 0x15,
                    },
                );
                r
            }
            0x19 => match param(0) {
                // How many licence strings the drive has read since 04h, and
                // how many were right. They are only in the lead-in, which
                // games leave the head outside of: any count is a modchip's.
                0x05 => ack(self, vec![0, 0]),
                0x20 => ack(self, vec![0x94, 0x09, 0x19, 0xC0]),
                _ => ack(self, vec![stat]),
            },
            0x1A => {
                let r = ack(self, vec![stat]);
                if let Some(d) = disc.as_ref() {
                    let mut resp = vec![0x02, 0x00, 0x20, 0x00];
                    resp.extend(
                        d.info
                            .licence
                            .bytes()
                            .chain(std::iter::repeat(b' '))
                            .take(4),
                    );
                    let delay = self.ready_at(now) - now + 33_868;
                    later(self, delay, 2, resp);
                }
                r
            }
            0x1E => {
                let r = ack(self, vec![stat]);
                let delay = self.ready_at(now) - now + CLOCK_HZ / 2;
                later(self, delay, 2, vec![self.stat()]);
                r
            }
            _ => self.raise(5, vec![stat | 1, 0x40], None),
        }
    }

    pub fn read(&mut self, addr: u32) -> u8 {
        match addr & 3 {
            0 => {
                // Bit 2 (XA-ADPCM playing) is not modelled.
                let mut s = self.index;
                if self.params.is_empty() {
                    s |= 1 << 3;
                }
                if self.params.len() < 16 {
                    s |= 1 << 4;
                }
                if !self.response.is_empty() {
                    s |= 1 << 5;
                }
                if !self.data.is_empty() {
                    s |= 1 << 6;
                }
                if self.command.is_some() {
                    s |= 1 << 7;
                }
                s
            }
            1 => self.response.pop_front().unwrap_or(0),
            2 => self.data.pop_front().unwrap_or(0),
            _ => match self.index & 1 {
                0 => self.irq_enable | 0xE0,
                _ => self.irq_flags | 0xE0,
            },
        }
    }

    /// Read a word of sector data (DMA).
    pub fn read_data_word(&mut self) -> u32 {
        let mut b = [0u8; 4];
        for x in &mut b {
            *x = self.data.pop_front().unwrap_or(0);
        }
        u32::from_le_bytes(b)
    }

    /// Returns whether the controller interrupts.
    pub fn write(&mut self, clock: u64, addr: u32, v: u8) -> bool {
        match (addr & 3, self.index) {
            (0, _) => {
                self.index = v & 3;
                false
            }
            (1, 0) => {
                let params: Vec<u8> = self.params.drain(..).collect();
                if self.debug {
                    eprintln!("cdrom: command {v:02x} {params:02x?} at {clock}");
                }
                self.response.clear();
                let delay = if v == 0x0A { 80_000 } else { ACK_DELAY };
                self.command = Some((clock + delay, v, params));
                false
            }
            (2, 0) => {
                if self.params.len() < 16 {
                    self.params.push_back(v);
                }
                false
            }
            (2, 1) => {
                self.irq_enable = v & 0x1F;
                self.irq_flags & self.irq_enable != 0
            }
            (3, 0) => {
                if v & 0x80 != 0 {
                    // The FIFO takes the sector, unless it still holds this one.
                    if self.data.is_empty() || self.fifo_count != self.sector_count {
                        self.data.clear();
                        self.fifo_count = self.sector_count;
                        let s = &self.sector;
                        let part = if self.mode & 0x20 != 0 {
                            &s[12..12 + 0x924]
                        } else {
                            &s[24..24 + 0x800]
                        };
                        self.data.extend(part.iter().copied());
                    }
                } else {
                    self.data.clear();
                }
                false
            }
            (3, 1) => {
                let waited = self.irq_flags & 7 != 0;
                self.irq_flags &= !(v & 0x1F);
                if v & 0x40 != 0 {
                    self.params.clear();
                }
                if waited && self.irq_flags & 7 == 0 {
                    self.irq_from = Some(clock + NEXT_IRQ);
                }
                false
            }
            (2, 2) => {
                self.pending_volume[0] = v;
                false
            }
            (3, 2) => {
                self.pending_volume[1] = v;
                false
            }
            (1, 3) => {
                self.pending_volume[2] = v;
                false
            }
            (2, 3) => {
                self.pending_volume[3] = v;
                false
            }
            (3, 3) => {
                if v & 0x20 != 0 {
                    self.volume = self.pending_volume;
                }
                false
            }
            _ => false,
        }
    }
}

/// Sectors in a turn of the disc's spiral at sector `lba`, in thousandths:
/// 9 at its start, and by the area the spiral covers from there.
fn turn_1000(lba: u32) -> u64 {
    ((81 + 5 * lba as u64 / MINUTE as u64) * 1_000_000).isqrt()
}

fn turn(lba: u32) -> u32 {
    (turn_1000(lba) / 1000) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disc::{DiscInfo, Track};
    use std::ops::Range;

    fn two_discs() -> Discs {
        let info = DiscInfo {
            tracks: vec![Track {
                number: 1,
                audio: false,
                pregap: 0,
                start: 0,
            }],
            sectors: 100,
            gaps: vec![],
            bad_q: vec![],
            files: vec![],
            licence: "SCEE".into(),
        };
        Discs::new(vec![info.clone(), info], &[])
    }

    /// Run the controller to `clock`, acknowledging every interrupt, and
    /// return their types and responses.
    fn answers(
        cd: &mut Cdrom,
        clock: u64,
        disc: &mut Option<Disc>,
        discs: &Discs,
    ) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        let take = |cd: &mut Cdrom, out: &mut Vec<(u8, Vec<u8>)>| {
            while cd.irq_flags & 7 != 0 {
                out.push((cd.irq_flags & 7, cd.response.drain(..).collect()));
                cd.index = 1;
                cd.write(0, 3, 0x1F);
            }
        };
        take(cd, &mut out);
        let mut now = 0;
        while now < clock {
            now = cd.next_event().min(clock);
            cd.run(now, disc, discs);
            take(cd, &mut out);
        }
        out
    }

    /// Send command `cmd` at `at` and return the interrupts up to `until`.
    fn ask(
        cd: &mut Cdrom,
        at: u64,
        cmd: u8,
        until: u64,
        disc: &mut Option<Disc>,
        discs: &Discs,
    ) -> Vec<(u8, Vec<u8>)> {
        cd.index = 0;
        cd.write(at, 1, cmd);
        answers(cd, until, disc, discs)
    }

    /// How LibCrypt games read their key: a seek onto a sector whose Q fails
    /// its checksum leaves the position of the one before.
    #[test]
    fn a_seek_onto_a_bad_q_reports_the_sector_before() {
        let mut discs = two_discs();
        discs.infos[0].bad_q = vec![50];
        let (d, ds) = (&mut discs.disc(0), &discs);
        d.as_mut().unwrap().supply(0, &[0; 100 * SECTOR]);
        for (frame, reported) in [(0x49, 0x49), (0x50, 0x49), (0x51, 0x51)] {
            let mut cd = Cdrom::new();
            cd.irq_enable = 0x1F;
            for x in [0x00, 0x02, frame] {
                cd.write(0, 2, x);
            }
            ask(&mut cd, 0, 0x02, 100_000, d, ds);
            let found = 40_000_000;
            let got = ask(&mut cd, 100_000, 0x15, found, d, ds);
            assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), vec![3, 2]);
            let got = ask(&mut cd, found, 0x11, found + 100_000, d, ds);
            let place = vec![0x01, 0x01, 0x00, 0x00, reported, 0x00, 0x02, reported];
            assert_eq!(got, vec![(3, place)]);
        }
    }

    #[test]
    fn changing_discs() {
        let discs = two_discs();
        let (d, ds) = (&mut discs.disc(0), &discs);
        let mut cd = Cdrom::new();
        cd.irq_enable = 0x1F;
        // Opening the lid stops the disc, with an error.
        cd.insert(1000, Some(1), d, ds);
        assert!(d.is_none());
        let got = answers(&mut cd, 2000, d, ds);
        assert_eq!(got, vec![(5, vec![0x11, LID_OPENED])]);
        // While it is open, the status shows it and reads fail.
        assert_eq!(
            ask(&mut cd, 2000, 0x01, 100_000, d, ds),
            vec![(3, vec![0x10])]
        );
        let got = ask(&mut cd, 100_000, 0x06, 200_000, d, ds);
        assert_eq!(got, vec![(5, vec![0x11, NOT_READY])]);
        let closed = 1000 + SWAP_TIME;
        assert_eq!(
            cd.lid,
            Lid::Swapping {
                at: closed,
                disc: 1
            }
        );
        // It closes on the new disc, which spins up; the lid bit stays
        // until a status is asked for.
        answers(&mut cd, closed, d, ds);
        assert_eq!(d.as_ref().map(|d| d.number), Some(1));
        assert_eq!(
            ask(&mut cd, closed, 0x01, closed + 100_000, d, ds),
            vec![(3, vec![0x10])]
        );
        let at = closed + 100_000;
        assert_eq!(
            ask(&mut cd, at, 0x01, at + 100_000, d, ds),
            vec![(3, vec![0x00])]
        );
        // The ID waits for the disc to spin up.
        let at = closed + 200_000;
        let got = ask(&mut cd, at, 0x1A, closed + SPIN_UP, d, ds);
        assert_eq!(got, vec![(3, vec![0x00])]);
        let at = closed + SPIN_UP + 60_000;
        let got = answers(&mut cd, at, d, ds);
        assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), vec![2]);
        assert_eq!(
            ask(&mut cd, at, 0x01, at + 100_000, d, ds),
            vec![(3, vec![0x02])]
        );
    }

    #[test]
    fn a_stopped_disc_spins_up_to_read() {
        let discs = two_discs();
        let (d, ds) = (&mut discs.disc(0), &discs);
        d.as_mut().unwrap().supply(0, &[0; 100 * SECTOR]);
        let mut cd = Cdrom::new();
        cd.irq_enable = 0x1F;
        cd.motor = true;
        let kinds = |got: Vec<(u8, Vec<u8>)>| got.iter().map(|g| g.0).collect::<Vec<_>>();
        // Stopped, its status says so.
        let at = CLOCK_HZ;
        let got = ask(&mut cd, 0, 0x08, at, d, ds);
        assert_eq!(got.last(), Some(&(2, vec![0])));
        // A read starts it, and gets its first sector once it is up.
        let got = ask(&mut cd, at, 0x06, at + SPIN_UP, d, ds);
        assert_eq!(kinds(got), [3]);
        assert!(!cd.motor);
        let got = answers(&mut cd, at + SPIN_UP + SECTOR_TIME * 3, d, ds);
        assert_eq!(got.first(), Some(&(1, vec![0x22])));
        // Stopping it as it starts leaves it stopped.
        ask(&mut cd, at * 4, 0x08, at * 5, d, ds);
        ask(&mut cd, at * 5, 0x06, at * 5 + SPIN_UP / 2, d, ds);
        let got = ask(&mut cd, at * 5 + SPIN_UP / 2, 0x08, at * 9, d, ds);
        assert_eq!(kinds(got), [3, 2]);
        assert!(!cd.motor);
        // Init and Standby start it too, and answer once it is up.
        for cmd in [0x0A, 0x07] {
            ask(&mut cd, at * 9, 0x08, at * 10, d, ds);
            assert_eq!(
                kinds(ask(&mut cd, at * 10, cmd, at * 10 + SPIN_UP, d, ds)),
                [3]
            );
            let got = answers(&mut cd, at * 11 + SPIN_UP, d, ds);
            assert_eq!(got, [(2, vec![2])]);
        }
    }

    #[test]
    fn starting_a_disc_that_spins_fails() {
        let discs = two_discs();
        let (d, ds) = (&mut discs.disc(0), &discs);
        d.as_mut().unwrap().supply(0, &[0; 100 * SECTOR]);
        let mut cd = Cdrom::new();
        cd.irq_enable = 0x1F;
        ask(&mut cd, 0, 0x06, CLOCK_HZ, d, ds);
        // The read goes on.
        let got = ask(&mut cd, CLOCK_HZ, 0x07, CLOCK_HZ + SECTOR_TIME * 4, d, ds);
        assert!(got.contains(&(5, vec![0x23, 0x20])));
        assert!(got.iter().filter(|g| g.0 == 1).count() >= 3);
        assert!(got.iter().all(|g| matches!(g.0, 1 | 5)));
    }

    #[test]
    fn a_command_drops_the_end_of_a_stop() {
        let discs = two_discs();
        let (d, ds) = (&mut discs.disc(0), &discs);
        let mut cd = Cdrom::new();
        cd.irq_enable = 0x1F;
        let got = ask(&mut cd, 0, 0x08, 100_000, d, ds);
        assert_eq!(got, [(3, vec![2])]);
        let got = ask(&mut cd, 100_000, 0x01, CLOCK_HZ * 2, d, ds);
        assert_eq!(got, [(3, vec![0])]);
        // Not another command's: GetID's comes after a Getstat too.
        cd.motor = true;
        ask(&mut cd, CLOCK_HZ * 2, 0x1A, CLOCK_HZ * 2 + 40_000, d, ds);
        let got = ask(&mut cd, CLOCK_HZ * 2 + 40_000, 0x01, CLOCK_HZ * 3, d, ds);
        assert!(got.iter().any(|g| g.0 == 2));
    }

    #[test]
    fn the_end_of_the_disc_stops_it() {
        let discs = two_discs();
        let (d, ds) = (&mut discs.disc(0), &discs);
        d.as_mut().unwrap().supply(96, &[0; 4 * SECTOR]);
        for (cmd, reading) in [(0x06, 0x20), (0x03, 0x80)] {
            let mut cd = Cdrom::new();
            cd.irq_enable = 0x1F;
            cd.motor = true;
            cd.setloc = Some(98);
            let got = ask(&mut cd, 0, cmd, CLOCK_HZ, d, ds);
            assert_eq!(got.last(), Some(&(4, vec![2])), "{cmd:x}");
            assert!(!cd.waiting);
            let sectors = got.iter().filter(|g| **g == (1, vec![2 | reading]));
            assert_eq!(sectors.count(), if cmd == 6 { 2 } else { 0 });
            assert!(!cd.motor);
            assert_eq!(cd.next_event(), u64::MAX);
        }
    }

    #[test]
    fn lid_left_open() {
        let discs = two_discs();
        let mut disc = discs.disc(0);
        let mut cd = Cdrom::new();
        cd.insert(1000, None, &mut disc, &discs);
        assert_eq!(cd.lid, Lid::Open);
        assert_eq!(cd.next_event(), u64::MAX);
        // Putting a disc in closes it at once.
        cd.insert(5000, Some(0), &mut disc, &discs);
        assert_eq!(cd.lid, Lid::Closed);
        assert_eq!(disc.as_ref().map(|d| d.number), Some(0));
    }

    #[test]
    fn disc_check_counters() {
        let discs = two_discs();
        let (d, ds) = (&mut discs.disc(0), &discs);
        let mut cd = Cdrom::new();
        cd.irq_enable = 0x1F;
        cd.write(0, 2, 0x04);
        let got = ask(&mut cd, 0, 0x19, 100_000, d, ds);
        assert_eq!(got, vec![(3, vec![0x02])]);
        // Two counters, not the status.
        cd.index = 0;
        cd.write(100_000, 2, 0x05);
        let got = ask(&mut cd, 100_000, 0x19, 200_000, d, ds);
        assert_eq!(got, vec![(3, vec![0, 0])]);
    }

    #[test]
    fn the_drive_takes_its_time() {
        let discs = two_discs();
        let (d, ds) = (&mut discs.disc(0), &discs);
        d.as_mut().unwrap().supply(0, &[0; 100 * SECTOR]);
        let ms = |t: u64| t * 1000 / CLOCK_HZ;
        // When a command's answer of kind `kind` comes.
        let mut cd = Cdrom::new();
        cd.irq_enable = 0x1F;
        let mut now = 0;
        let mut time = |cd: &mut Cdrom, params: &[u8], cmd: u8, kind: u8| {
            cd.index = 0;
            for &p in params {
                cd.write(now, 2, p);
            }
            cd.write(now, 1, cmd);
            let start = now;
            loop {
                now = cd.next_event();
                cd.run(now, d, ds);
                let got = cd.irq_flags & 7;
                cd.index = 1;
                cd.write(now, 3, 0x1F);
                if got == kind {
                    return ms(now - start);
                }
            }
        };
        // A read's first sector, after the head has found it.
        let mut read = |cd: &mut Cdrom, setup: &[(&[u8], u8, u8)], wanted: Range<u64>| {
            for &(params, cmd, kind) in setup {
                time(cd, params, cmd, kind);
            }
            let took = time(cd, &[], 0x06, 1);
            assert!(wanted.contains(&took), "{took}: {wanted:?}");
            // A pause goes round a turn, or does nothing when paused.
            let turns = if cd.mode & 0x80 != 0 { 40..54 } else { 80..107 };
            let took = time(cd, &[], 0x09, 2);
            assert!(turns.contains(&took), "{took}: {turns:?}");
            assert_eq!(time(cd, &[], 0x09, 2), 0);
        };
        let (fast, slow) = ((&[0x80][..], 0x0E, 3), (&[0][..], 0x0E, 3));
        read(&mut cd, &[], 26..70);
        // The disc speeds up once.
        read(&mut cd, &[fast], 550..580);
        read(&mut cd, &[fast], 7..80);
        read(&mut cd, &[slow], 840..870);
        // It stops sooner from single speed, which Init takes it back to.
        assert_eq!(time(&mut cd, &[], 0x08, 2), 409);
        assert_eq!(time(&mut cd, &[], 0x07, 2), 1002);
        time(&mut cd, &[0x80], 0x0E, 3);
        assert_eq!(time(&mut cd, &[], 0x08, 2), 762);
        assert_eq!(time(&mut cd, &[], 0x0A, 2), 1832);
        assert_eq!(time(&mut cd, &[], 0x0A, 2), 120);
        time(&mut cd, &[0x80], 0x0E, 3);
        assert_eq!(time(&mut cd, &[], 0x0A, 2), 832);
    }

    #[test]
    fn a_seek_says_where_it_goes() {
        let discs = two_discs();
        let (d, ds) = (&mut discs.disc(0), &discs);
        d.as_mut().unwrap().supply(0, &[0; 100 * SECTOR]);
        for cmd in [0x06, 0x15, 0x16, 0x03] {
            let mut cd = Cdrom::new();
            cd.irq_enable = 0x1F;
            assert_eq!(cd.seeking_to(), None);
            cd.setloc = Some(90);
            ask(&mut cd, 0, cmd, ACK_DELAY + 1, d, ds);
            assert_eq!(cd.seeking_to(), Some(90), "{cmd:x}");
            // Not once it is there.
            answers(&mut cd, CLOCK_HZ, d, ds);
            assert_eq!(cd.seeking_to(), None, "{cmd:x}");
        }
    }

    /// GetlocL has only the header of a data sector the drive found since it
    /// last moved: games poll it to hear that a seek has ended.
    #[test]
    fn getloc_l_fails_until_a_sector_is_found() {
        let mut discs = two_discs();
        discs.infos[0].tracks.push(Track {
            number: 2,
            audio: true,
            pregap: 60,
            start: 60,
        });
        let (d, ds) = (&mut discs.disc(0), &discs);
        let mut data = vec![0; 100 * SECTOR];
        for (lba, sector) in data.chunks_mut(SECTOR).enumerate() {
            sector[12..16].copy_from_slice(&[0, 2, bcd(lba as u8), 2]);
        }
        d.as_mut().unwrap().supply(0, &data);

        let mut cd = Cdrom::new();
        cd.irq_enable = 0x1F;
        let mut now = 0;
        // Send a command to a sector, then `wait`, and ask for the header:
        // the frame it has, or the error.
        let mut found = |cmd: u8, to: Option<u32>, wait: u64| {
            if to.is_some() {
                cd.setloc = to;
            }
            ask(&mut cd, now, cmd, now + ACK_DELAY + 1, d, ds);
            answers(&mut cd, now + wait, d, ds);
            now += wait;
            let got = ask(&mut cd, now, 0x10, now + ACK_DELAY + 1, d, ds);
            now += ACK_DELAY + 1;
            // A sector's interrupt may come first.
            match got.iter().find(|(kind, _)| [3, 5].contains(kind)) {
                Some((3, header)) => Ok(header[2]),
                Some((_, error)) => Err((error[0] & 1, error[1])),
                None => panic!("no answer"),
            }
        };
        const NOT_YET: Result<u8, (u8, u8)> = Err((1, NOT_READY));
        let (soon, later) = (ACK_DELAY + 1, CLOCK_HZ / 4);
        assert_eq!(found(0x01, None, soon), NOT_YET, "nothing read yet");
        // A read, elsewhere, and paused there.
        assert_eq!(found(0x06, Some(10), soon), NOT_YET);
        assert!(found(0x01, None, later).is_ok_and(|frame| frame >= 0x10));
        assert_eq!(found(0x1B, Some(40), soon), NOT_YET);
        assert!(found(0x01, None, later).is_ok_and(|frame| frame >= 0x40));
        assert!(found(0x09, None, later).is_ok_and(|frame| frame >= 0x40));
        // SeekL finds the sector by its header, SeekP by the subchannel.
        assert_eq!(found(0x15, Some(20), soon), NOT_YET);
        assert_eq!(found(0x01, None, later), Ok(0x20));
        assert_eq!(found(0x16, Some(30), soon), NOT_YET);
        assert_eq!(found(0x01, None, later), NOT_YET);
        // Audio has none.
        assert_eq!(found(0x15, Some(70), later), NOT_YET);
        assert_eq!(found(0x03, Some(70), later), NOT_YET);
        // Nor has a stopped disc.
        assert!(found(0x15, Some(20), later).is_ok());
        assert_eq!(found(0x08, None, CLOCK_HZ), NOT_YET);
    }

    #[test]
    fn a_pause_waits_for_the_head() {
        let discs = two_discs();
        let (d, ds) = (&mut discs.disc(0), &discs);
        d.as_mut().unwrap().supply(0, &[0; 100 * SECTOR]);
        for cmd in [0x06, 0x15, 0x16, 0x03] {
            let mut cd = Cdrom::new();
            cd.irq_enable = 0x1F;
            cd.setloc = Some(50);
            let got = ask(&mut cd, 0, cmd, 30_000, d, ds);
            assert_eq!(got, [(3, vec![2])]);
            // Refused, and the drive goes on.
            let got = ask(&mut cd, 30_000, 0x09, 60_000, d, ds);
            assert_eq!(got, [(5, vec![0x43, 0x80])], "{cmd:x}");
            let there = cd.drive_at;
            cd.run(there, d, ds);
            let got = ask(&mut cd, there, 0x09, there + CLOCK_HZ / 5, d, ds);
            assert_eq!(got.last(), Some(&(2, vec![2])), "{cmd:x}");
            assert!(got.iter().all(|g| g.0 != 5));
        }
    }

    #[test]
    fn the_head_travels_as_measured() {
        let cd = Cdrom::new();
        let travel = |from, to| cd.travel(from, to) * 1000 / CLOCK_HZ;
        // Just ahead, the sectors pass; just behind, they do after a jump.
        assert_eq!((travel(1000, 1001), travel(1000, 1009)), (26, 120));
        assert_eq!((travel(1000, 1000), travel(1000, 992)), (120, 13));
        // Jumps, whose quicker kind goes less far further out.
        assert_eq!((travel(1000, 1200), travel(1000, 1400)), (50, 100));
        assert_eq!(
            (travel(300_000, 300_050), travel(300_000, 300_200)),
            (50, 100)
        );
        // The sled.
        assert_eq!((travel(0, 7200), travel(324_000, 0)), (313, 900));
        // The spiral's turns.
        let minutes = [0, 5, 20, 40, 60, 74];
        assert_eq!(minutes.map(|m| turn(m * MINUTE)), [9, 10, 13, 16, 19, 21]);
    }

    #[test]
    fn unread_sectors_are_missed() {
        let mut info = two_discs().disc(0).unwrap().info;
        info.sectors = 100;
        // Every byte of a sector is its number.
        let data: Vec<u8> = (0..100 * SECTOR).map(|i| (i / SECTOR) as u8).collect();
        let discs = Discs::new(vec![info], &data);
        let (d, ds) = (&mut discs.disc(0), &discs);
        let mut cd = Cdrom::new();
        cd.irq_enable = 0x1F;
        cd.write(0, 1, 0x06);
        let ack = |cd: &mut Cdrom| {
            cd.index = 1;
            cd.write(0, 3, 0x1F);
        };
        cd.run(ACK_DELAY, d, ds);
        ack(&mut cd);
        // The first sector interrupts, and is left for twenty more.
        let first = cd.drive_at;
        cd.run(first + 20 * SECTOR_TIME, d, ds);
        assert_eq!((cd.irq_flags & 7, cd.sector[100]), (1, 0));
        // Then comes the newest, and nothing after it.
        ack(&mut cd);
        cd.run(first + 20 * SECTOR_TIME, d, ds);
        assert_eq!((cd.irq_flags & 7, cd.sector[100]), (1, 20));
        ack(&mut cd);
        cd.run(first + 20 * SECTOR_TIME, d, ds);
        assert_eq!(cd.irq_flags & 7, 0);
        // One read in time is not missed.
        cd.run(first + 21 * SECTOR_TIME, d, ds);
        assert_eq!((cd.irq_flags & 7, cd.sector[100]), (1, 21));
    }

    #[test]
    fn xa_shift_makes_quieter() {
        // A mono 4-bit sector, filter 0: in the first sound group, block 0
        // has shift 12 and block 1 shift 0, every sample 1. A block's sample
        // is its nibble shifted down from the top of 16 bits: 1 and 4096.
        let mut s = vec![0u8; SECTOR];
        s[24 + 4] = 12;
        s[24 + 5] = 0;
        for i in 0..28 {
            s[24 + 16 + i * 4] = 0x11;
        }
        let mut cd = Cdrom::new();
        cd.decode_xa(&s);
        let out: Vec<i16> = cd.audio.iter().map(|&(l, _)| l).collect();
        // 28 samples at 37.8 kHz are about 33 at 44.1 kHz, after the two
        // that rise from silence.
        assert!(out[2..33].iter().all(|&v| v == 1));
        assert!(out[34..66].iter().all(|&v| v == 4096));
    }

    #[test]
    fn play_reports_alternate_times() {
        let info = DiscInfo {
            tracks: vec![Track {
                number: 1,
                audio: true,
                pregap: 0,
                start: 0,
            }],
            sectors: 100,
            gaps: vec![],
            bad_q: vec![],
            files: vec![],
            licence: String::new(),
        };
        // Every frame: left 100, right -300.
        let frame = [100i16.to_le_bytes(), (-300i16).to_le_bytes()].concat();
        let data: Vec<u8> = frame.iter().copied().cycle().take(100 * SECTOR).collect();
        let discs = Discs::new(vec![info], &data);
        let (d, ds) = (&mut discs.disc(0), &discs);
        let mut cd = Cdrom::new();
        cd.irq_enable = 0x1F;
        cd.write(0, 2, 0x04);
        ask(&mut cd, 0, 0x0E, 100_000, d, ds);
        let got = ask(&mut cd, 100_000, 0x03, 100_000 + 25 * SECTOR_TIME, d, ds);
        let reports: Vec<Vec<u8>> = got
            .into_iter()
            .filter(|g| g.0 == 1)
            .map(|g| g.1[1..].to_vec())
            .collect();
        assert_eq!(
            reports,
            vec![
                // 00:02:00 absolute, 00:00:10 in the track, 00:02:20.
                vec![0x01, 0x01, 0x00, 0x02, 0x00, 0x2C, 0x81],
                vec![0x01, 0x01, 0x00, 0x80, 0x10, 0x2C, 0x81],
                vec![0x01, 0x01, 0x00, 0x02, 0x20, 0x2C, 0x81],
            ]
        );
    }

    /// With another sector waiting, a game that acknowledges one before it
    /// asks for its data still gets that one's.
    #[test]
    fn a_sector_waits_a_little_after_the_last() {
        let (d, ds) = (&mut None, &Discs::default());
        let mut cd = Cdrom::new();
        cd.irq_enable = 0x1F;
        let sector = |n: u8| Some(vec![n; SECTOR].into_boxed_slice());
        assert!(cd.raise(1, vec![1], sector(1)));
        assert!(!cd.raise(1, vec![2], sector(2)));
        let ask = |cd: &mut Cdrom, clock| {
            cd.index = 0;
            cd.write(clock, 3, 0);
            cd.write(clock, 3, 0x80);
            cd.read(2)
        };
        let now = 5_000;
        cd.index = 1;
        assert!(!cd.write(now, 3, 0x1F));
        assert!(!cd.run(now + NEXT_IRQ - 1, d, ds));
        assert_eq!((cd.irq_flags, cd.read(1)), (0, 1));
        assert_eq!(ask(&mut cd, now + NEXT_IRQ - 1), 1);
        assert_eq!(cd.next_event(), now + NEXT_IRQ);
        assert!(cd.run(now + NEXT_IRQ, d, ds));
        assert_eq!((cd.irq_flags, cd.read(1)), (1, 2));
        assert_eq!(ask(&mut cd, now + NEXT_IRQ), 2);
    }
}
