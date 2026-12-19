//! dmg-acid2 and cgb-acid2: PPU rendering checked pixel by pixel against the
//! reference images. Fetch the ROMs with `scripts/fetch-test-roms.sh`.

mod common;

use hoist_gb::{GameBoy, Model};

/// A reference image's pixels as RGB.
fn reference_rgb(png_bytes: &[u8]) -> Vec<u8> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    // Expand palettes and low bit depths to 8-bit samples.
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut buf).unwrap();
    let channels = frame.color_type.samples();
    buf[..frame.buffer_size()]
        .chunks(channels)
        .flat_map(|px| {
            if channels < 3 {
                [px[0]; 3]
            } else {
                [px[0], px[1], px[2]]
            }
        })
        .collect()
}

fn check(name: &str, reference: &str, model: Model) {
    let (Some(rom), Some(reference)) = (common::read(name), common::read(reference)) else {
        return;
    };
    let mut gb = GameBoy::new(&rom).unwrap();
    assert_eq!(
        gb.model, model,
        "{name} runs on the model its header asks for"
    );
    for _ in 0..60 {
        gb.run_frame().unwrap();
    }
    let got: Vec<u8> = gb
        .framebuffer()
        .chunks(4)
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    let want = reference_rgb(&reference);
    let wrong = got
        .chunks(3)
        .zip(want.chunks(3))
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(wrong, 0, "{name}: {wrong} pixels differ from the reference");
}

#[test]
fn dmg_acid2() {
    check(
        "gb/acid/dmg-acid2.gb",
        "gb/acid/dmg-acid2-ref.png",
        Model::Dmg,
    );
}

#[test]
fn cgb_acid2() {
    check(
        "gb/acid/cgb-acid2.gbc",
        "gb/acid/cgb-acid2-ref.png",
        Model::Cgb,
    );
}
