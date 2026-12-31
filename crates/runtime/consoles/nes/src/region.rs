//! The console a game runs on: NTSC, or PAL as sold in Europe and Australia.
//! From NESdev's wiki, <https://www.nesdev.org/wiki/Cycle_reference_chart>.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Ntsc,
    Pal,
}

impl Region {
    /// The CPU's clock.
    pub const fn cpu_hz(self) -> u64 {
        match self {
            Region::Ntsc => 1_789_773,
            Region::Pal => 1_662_607,
        }
    }

    /// Frames a second: 29,780.5 or 33,247.5 CPU cycles each.
    pub const fn fps(self) -> f64 {
        match self {
            Region::Ntsc => 60.0988,
            Region::Pal => 50.0070,
        }
    }

    /// Dots a second: 1.5 to a cycle of NTSC's colour carrier (315/88 MHz), or
    /// 1.2 to one of PAL's (4.43361875 MHz).
    pub const fn dot_hz(self) -> f64 {
        match self {
            Region::Ntsc => 315e6 / 88.0 * 1.5,
            Region::Pal => 5_320_342.5,
        }
    }

    /// Lines in a frame, the ones that don't show too.
    pub const fn lines(self) -> u16 {
        match self {
            Region::Ntsc => 262,
            Region::Pal => 312,
        }
    }

    /// Whole dots the picture chip draws in this many CPU cycles: 3 in each,
    /// or 3.2.
    #[inline(always)]
    pub fn dots(self, cycles: u64) -> u64 {
        match self {
            Region::Ntsc => cycles * 3,
            Region::Pal => cycles * 16 / 5,
        }
    }

    /// CPU cycles until it has drawn this many. `u64::MAX`, for never, stays
    /// far off.
    #[inline(always)]
    pub fn cycles(self, dots: u64) -> u64 {
        match self {
            Region::Ntsc => dots.div_ceil(3),
            Region::Pal => dots.saturating_mul(5).div_ceil(16),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_are_the_first_with_that_many_dots() {
        for region in [Region::Ntsc, Region::Pal] {
            for dots in 1..1000 {
                let cycles = region.cycles(dots);
                assert!(region.dots(cycles) >= dots && region.dots(cycles - 1) < dots);
            }
            let frame = region.lines() as f64 * 341.0 / region.dots(10) as f64 * 10.0;
            let fps = region.cpu_hz() as f64 / frame;
            assert!((fps - region.fps()).abs() < 0.02, "{fps}");
            assert!(region.cycles(u64::MAX) > u64::MAX / 32);
        }
    }
}
