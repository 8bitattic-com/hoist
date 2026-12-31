//! The shape a television gives a picture.

/// A television standard.
///
/// Consoles count out a line's dots at rates of their own, so a dot is
/// seldom as wide as a line is tall. On a 4:3 screen it is at a rate every
/// standard has: 135/11 MHz on NTSC and 14.75 MHz on PAL, for the lines of a
/// whole frame. A field has half of those, twice as far apart, so for them it
/// is half as much.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tv {
    Ntsc,
    Pal,
}

impl Tv {
    /// The dots a second that are as wide as a field's lines are apart.
    const fn square_hz(self) -> f64 {
        match self {
            Tv::Ntsc => 135e6 / 22.0,
            Tv::Pal => 14.75e6 / 2.0,
        }
    }

    /// The width over the height of a picture `dots` wide, at `dot_hz` dots
    /// a second, and `lines` of a field tall. An interlaced picture has two
    /// rows to each of those lines.
    pub fn aspect(self, dots: f64, dot_hz: f64, lines: f64) -> f32 {
        (dots * self.square_hz() / dot_hz / lines) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole of a 4:3 picture, by the rates and sizes in Rec. 601's
    /// terms: 640 by 480, and 768 by 576.
    #[test]
    fn a_whole_screen_is_4_by_3() {
        assert_eq!(Tv::Ntsc.aspect(640.0, 135e6 / 11.0, 240.0), 4.0 / 3.0);
        assert_eq!(Tv::Pal.aspect(768.0, 14.75e6, 288.0), 4.0 / 3.0);
    }
}
