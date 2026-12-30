//! The pictures and sound that tests read, and the example programs save.

use std::path::Path;

/// A PNG's pixels, greys as RGB too, with its width and height.
pub fn read_png(bytes: &[u8]) -> (Vec<[u8; 3]>, u32, u32) {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().expect("a PNG");
    let mut buf = vec![0; reader.output_buffer_size().expect("a size")];
    let info = reader.next_frame(&mut buf).expect("a PNG");
    let pixels = buf[..info.buffer_size()]
        .chunks_exact(info.color_type.samples())
        .map(|p| match *p {
            [r, g, b, ..] => [r, g, b],
            _ => [p[0]; 3],
        })
        .collect();
    (pixels, info.width, info.height)
}

/// Save RGBA `pixels`.
pub fn write_png(
    path: impl AsRef<Path>,
    pixels: &[u8],
    width: u32,
    height: u32,
) -> Result<(), String> {
    let path = path.as_ref();
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut png = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    let mut writer = png.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(pixels).map_err(|e| e.to_string())
}

/// Save interleaved stereo `samples` as a WAV file of 16 bits.
pub fn write_wav(path: impl AsRef<Path>, samples: &[f32], rate: u32) -> Result<(), String> {
    let size = samples.len() as u32 * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    out.extend(rate.to_le_bytes());
    out.extend((rate * 4).to_le_bytes());
    out.extend(b"\x04\0\x10\0data");
    out.extend(size.to_le_bytes());
    for s in samples {
        out.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    let path = path.as_ref();
    std::fs::write(path, out).map_err(|e| format!("{}: {e}", path.display()))
}
