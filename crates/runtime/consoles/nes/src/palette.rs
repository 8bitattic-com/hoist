//! The NES colour palette, generated from the 2C02's NTSC signal levels
//! (after the method on the NESdev wiki's "NTSC video" page) instead of
//! copied from an emulator's table.

/// RGB for each of the 64 palette entries.
pub fn ntsc() -> [[u8; 3]; 64] {
    // Signal levels in volts: low then high for each of the four luma levels.
    const LOW: [f32; 4] = [0.228, 0.312, 0.552, 0.880];
    const HIGH: [f32; 4] = [0.616, 0.840, 1.100, 1.100];
    const BLACK: f32 = 0.312;
    const WHITE: f32 = 1.100;
    const SATURATION: f32 = 1.6;
    let mut out = [[0u8; 3]; 64];
    for (p, rgb) in out.iter_mut().enumerate() {
        let colour = p & 0x0F;
        let mut level = (p >> 4) & 3;
        if colour > 13 {
            level = 1; // $xE and $xF are black
        }
        let (mut lo, mut hi) = (LOW[level], HIGH[level]);
        if colour == 0 {
            lo = hi;
        }
        if colour > 12 {
            hi = lo;
        }
        let (mut y, mut i, mut q) = (0f32, 0f32, 0f32);
        for phase in 0..12 {
            let in_phase = (colour + phase) % 12 < 6;
            let s = if in_phase { hi } else { lo };
            let s = (s - BLACK) / (WHITE - BLACK);
            // Demodulated at the colour burst's phase. The phase and the
            // saturation are fitted to the widely used 2C02 palette that the
            // same method produces (Mesen's default, under 2 levels of error
            // per channel).
            let a = std::f32::consts::PI * (phase as f32 + 4.0) / 6.0;
            y += s / 12.0;
            i += s * a.cos() / 12.0 * SATURATION;
            q += s * a.sin() / 12.0 * SATURATION;
        }
        let r = y + 0.946882 * i + 0.623557 * q;
        let g = y - 0.274788 * i - 0.635691 * q;
        let b = y - 1.108545 * i + 1.709007 * q;
        let to8 = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        *rgb = [to8(r), to8(g), to8(b)];
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn hues_land_where_expected() {
        let p = super::ntsc();
        assert_eq!(p[0x0F], [0, 0, 0]);
        assert_eq!(p[0x30], [255, 255, 255]);
        // Close to the common 2C02 palette: $16 red, $22 sky blue.
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 6);
        assert!(near(p[0x16], [181, 49, 32]), "{:?}", p[0x16]);
        assert!(near(p[0x22], [146, 144, 255]), "{:?}", p[0x22]);
        let [r, g, b] = p[0x01];
        assert!(b > r && b > g, "$01 is blue: {:?}", p[0x01]);
        let [r, g, b] = p[0x16];
        assert!(r > g && r > b, "$16 is red: {:?}", p[0x16]);
        let [r, g, b] = p[0x2A];
        assert!(g > r && g > b, "$2A is green: {:?}", p[0x2A]);
    }
}
