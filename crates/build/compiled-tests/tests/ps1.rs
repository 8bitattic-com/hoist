mod common;
use common::Rom;
use common::module::{Game, check, folder, test_rom};
use hoist_ps1::disc::SECTOR;

include!(concat!(env!("OUT_DIR"), "/ps1.rs"));

#[test]
fn compiled_code_matches_the_interpreter() {
    common::check(ROMS);
}

/// The image of a disc that boots `program`.
fn disc(program: &[u8]) -> Vec<u8> {
    const VOLUME: usize = 16;
    const PATHS: usize = 18;
    const ROOT: usize = 19;
    const CNF: usize = 20;
    const PROGRAM: usize = 21;
    let cnf = b"BOOT = cdrom:\\TEST.EXE;1\r\n";

    // A number of 32 bits, in both byte orders.
    let both = |v: usize| {
        let v = v as u32;
        [v.to_le_bytes(), v.to_be_bytes()].concat()
    };
    // A folder's entry for a file, or for a folder.
    let entry = |name: &[u8], sector: usize, size: usize, folder: bool| {
        let mut e = vec![0; (33 + name.len()).next_multiple_of(2)];
        e[0] = e.len() as u8;
        e[2..10].copy_from_slice(&both(sector));
        e[10..18].copy_from_slice(&both(size));
        e[25] = if folder { 2 } else { 0 };
        e[28..32].copy_from_slice(&[1, 0, 0, 1]);
        e[32] = name.len() as u8;
        e[33..33 + name.len()].copy_from_slice(name);
        e
    };
    let mut volume = vec![0; 2048];
    let mut put = |at: usize, bytes: &[u8]| volume[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, b"\x01CD001\x01");
    put(80, &both(PROGRAM + program.len().div_ceil(2048)));
    put(120, &[1, 0, 0, 1, 1, 0, 0, 1]);
    put(128, &[0, 8, 8, 0]);
    put(132, &both(10));
    put(140, &(PATHS as u32).to_le_bytes());
    put(156, &entry(&[0], ROOT, 2048, true));
    let root = [
        entry(&[0], ROOT, 2048, true),
        entry(&[1], ROOT, 2048, true),
        entry(b"SYSTEM.CNF;1", CNF, cnf.len(), false),
        entry(b"TEST.EXE;1", PROGRAM, program.len(), false),
    ];
    let parts: [(usize, &[u8]); 7] = [
        (4, b"America"),
        (VOLUME, &volume),
        (VOLUME + 1, b"\xFFCD001\x01"),
        (PATHS, &[1, 0, ROOT as u8, 0, 0, 0, 1, 0, 0, 0]),
        (ROOT, &root.concat()),
        (CNF, cnf),
        (PROGRAM, program),
    ];

    let sectors = PROGRAM + program.len().div_ceil(2048) + 150;
    let mut image = vec![0; sectors * SECTOR];
    let bcd = |v: usize| ((v / 10) << 4 | (v % 10)) as u8;
    for (n, sector) in image.chunks_mut(SECTOR).enumerate() {
        sector[1..11].fill(0xFF);
        let at = n + 150;
        sector[12..16].copy_from_slice(&[bcd(at / 4500), bcd(at / 75 % 60), bcd(at % 75), 2]);
        sector[16..24].copy_from_slice(&[0, 0, 8, 0, 0, 0, 8, 0]);
    }
    for (first, bytes) in parts {
        for (n, bytes) in bytes.chunks(2048).enumerate() {
            image[(first + n) * SECTOR + 24..][..bytes.len()].copy_from_slice(bytes);
        }
    }
    image
}

#[test]
fn a_module_plays_as_the_interpreter_does() {
    let dir = folder("ps1");
    let program =
        std::fs::read(test_rom("ps1/gpu/animated-triangle/animated-triangle.exe")).unwrap();
    std::fs::write(dir.join("game.bin"), disc(&program)).unwrap();
    let path = dir.join("game.cue");
    let cue = "FILE \"game.bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n";
    std::fs::write(&path, cue).unwrap();
    let bios = Some(test_rom("ps1/bios/openbios.bin"));
    let game = Game {
        path,
        bios,
        frames: 500,
        left: 0,
    };
    check::<hoist_ps1::Ps1Runtime>(&dir, &game);
}
