//! Third-party test suites run on the real machine: mooneye, SameSuite,
//! Blargg's sound, timing and OAM bug tests, and the Mealybug Tearoom
//! picture tests. Fetch them with `scripts/fetch-test-roms.sh`.
//!
//! Each suite lists the tests known to fail. A suite's test fails if any
//! other test fails, and also if a known failure now passes, so the lists
//! (and the compatibility page) stay accurate.

mod common;

use hoist_gb::GameBoy;
use hoist_isa_sm83 as sm83;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// One test ROM to run, named by its path under the suite's folder.
struct Case {
    name: String,
    path: PathBuf,
}

/// The `.gb` and `.gbc` files under `test-roms/gb/<dir>`, sorted, that `keep`
/// accepts (given their name relative to `dir`); `None` if the suite is missing.
fn cases(dir: &str, keep: impl Fn(&str) -> bool) -> Option<Vec<Case>> {
    let root = common::rom_dir().join("gb").join(dir);
    if !root.is_dir() {
        eprintln!(
            "skipping: {} not found (run scripts/fetch-test-roms.sh)",
            root.display()
        );
        return None;
    }
    let mut out = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "gb" || x == "gbc") {
                let name = p
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                if keep(&name) {
                    out.push(Case { name, path: p });
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Some(out)
}

/// Run every case (in parallel) and check the outcomes against the known
/// failures. `run` returns `Ok` on a pass and a description of the failure
/// otherwise.
fn judge(
    suite: &str,
    cases: Vec<Case>,
    known_failures: &[&str],
    run: impl Fn(&Case) -> Result<(), String> + Sync,
) {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(c) = cases.get(i) else { break };
                    let r = run(c);
                    results.lock().unwrap().push((c.name.clone(), r));
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| a.0.cmp(&b.0));

    for k in known_failures {
        assert!(
            results.iter().any(|(n, _)| n == k),
            "{suite}: known failure {k} is not in the suite"
        );
    }
    let passed = results.iter().filter(|(_, r)| r.is_ok()).count();
    eprintln!("{suite}: {passed}/{} pass", results.len());
    let mut wrong = Vec::new();
    for (name, r) in &results {
        let known = known_failures.contains(&name.as_str());
        match r {
            Err(e) if !known => wrong.push(format!("  fails: {name}: {e}")),
            Ok(()) if known => wrong.push(format!("  now passes (not a known failure): {name}")),
            _ => {}
        }
    }
    assert!(wrong.is_empty(), "{suite}:\n{}", wrong.join("\n"));
}

/// Run frames until `done` gives an answer, or the frames run out.
fn run_until(
    gb: &mut GameBoy,
    frames: u32,
    mut done: impl FnMut(&GameBoy) -> Option<Result<(), String>>,
) -> Result<(), String> {
    for f in 0..frames {
        gb.run_frame().map_err(|e| e.to_string())?;
        if f % 10 == 9
            && let Some(r) = done(gb)
        {
            return r;
        }
    }
    Err("timed out".into())
}

/// The mooneye protocol, which SameSuite shares: the test leaves 3, 5, 8,
/// 13, 21, 34 in B, C, D, E, H, L when it passes, and 0x42 in all of them
/// when it fails.
fn fibonacci(gb: &GameBoy) -> Option<Result<(), String>> {
    let regs = [sm83::B, sm83::C, sm83::D, sm83::E, sm83::H, sm83::L].map(|r| gb.cpu.regs.get(r));
    match regs {
        [3, 5, 8, 13, 21, 34] => Some(Ok(())),
        [0x42, 0x42, 0x42, 0x42, 0x42, 0x42] => Some(Err("failed".into())),
        _ => None,
    }
}

/// Blargg's protocol for tests with cartridge RAM: 0x80 at $A000 while
/// running, then the result code, with DE B0 61 at $A001 and the text the
/// test printed from $A004.
fn blargg(gb: &GameBoy) -> Option<Result<(), String>> {
    let ram = &gb.machine.cart.ram;
    if ram.len() < 4 || ram[1..4] != [0xDE, 0xB0, 0x61] || ram[0] == 0x80 {
        return None;
    }
    if ram[0] == 0 {
        return Some(Ok(()));
    }
    let text: String = ram[4..]
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(Err(format!(
        "code {:02x}: {}",
        ram[0],
        truncate(&text, 120)
    )))
}

fn truncate(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

/// Run for `frames` frames, then compare the screen with `reference`.
fn screenshot(gb: &mut GameBoy, frames: u32, reference: &Path) -> Result<(), String> {
    for _ in 0..frames {
        gb.run_frame().map_err(|e| e.to_string())?;
    }
    match common::pixels_differing(gb, &read(reference)) {
        0 => Ok(()),
        n => Err(format!("{n} pixels differ from the reference")),
    }
}

/// mooneye's tests for the Game Boy (DMG), which also pass on a Game Boy
/// Pocket (MGB) or Super Game Boy (S): those whose name has no model suffix,
/// or a suffix that includes the DMG.
#[test]
fn mooneye() {
    let Some(cases) = cases("mooneye-test-suite", |n| {
        let suite = n.starts_with("acceptance/") || n.starts_with("emulator-only/");
        let stem = n.rsplit('/').next().unwrap().trim_end_matches(".gb");
        let for_dmg = match stem.rsplit_once('-') {
            None => true,
            Some((_, model)) => ["dmgABC", "dmgABCmgb", "GS"].contains(&model),
        };
        suite && for_dmg
    }) else {
        return;
    };
    judge(
        "mooneye",
        cases,
        &[
            // Memory accesses inside an instruction happen at its end.
            "acceptance/add_sp_e_timing.gb",
            "acceptance/call_cc_timing.gb",
            "acceptance/call_cc_timing2.gb",
            "acceptance/call_timing.gb",
            "acceptance/call_timing2.gb",
            "acceptance/jp_cc_timing.gb",
            "acceptance/jp_timing.gb",
            "acceptance/ld_hl_sp_e_timing.gb",
            "acceptance/pop_timing.gb",
            "acceptance/push_timing.gb",
            "acceptance/ret_cc_timing.gb",
            "acceptance/ret_timing.gb",
            "acceptance/reti_timing.gb",
            "acceptance/rst_timing.gb",
            // Interrupt dispatch is atomic.
            "acceptance/interrupts/ie_push.gb",
            // OAM DMA is instant.
            "acceptance/oam_dma/reg_read.gb",
            "acceptance/oam_dma/sources-GS.gb",
            "acceptance/oam_dma_restart.gb",
            "acceptance/oam_dma_start.gb",
            "acceptance/oam_dma_timing.gb",
            // Picture timing.
            "acceptance/ppu/hblank_ly_scx_timing-GS.gb",
            "acceptance/ppu/intr_2_mode0_timing.gb",
            "acceptance/ppu/intr_2_mode0_timing_sprites.gb",
            "acceptance/ppu/intr_2_mode3_timing.gb",
            "acceptance/ppu/intr_2_oam_ok_timing.gb",
            "acceptance/ppu/lcdon_timing-GS.gb",
            "acceptance/ppu/lcdon_write_timing-GS.gb",
            "acceptance/ppu/stat_lyc_onoff.gb",
            "acceptance/ppu/vblank_stat_intr-GS.gb",
            // The timer's delay on overflow.
            "acceptance/timer/tima_reload.gb",
            "acceptance/timer/tima_write_reloading.gb",
            "acceptance/timer/tma_write_reloading.gb",
            // MBC1 multicarts.
            "emulator-only/mbc1/multicart_rom_8Mb.gb",
            // State the boot ROM leaves: DIV's phase, unused I/O bits.
            "acceptance/boot_div-dmgABCmgb.gb",
            "acceptance/boot_hwio-dmgABCmgb.gb",
            "acceptance/serial/boot_sclk_align-dmgABCmgb.gb",
        ],
        |c| run_until(&mut common::boot(&read(&c.path), false), 60 * 20, fibonacci),
    );
}

/// SameSuite, on the Game Boy Color, leaving out tests for particular chip
/// revisions and the Super Game Boy.
#[test]
fn same_suite() {
    let Some(cases) = cases("same-suite", |n| {
        !n.starts_with("sgb/")
            && !["-A.gb", "-cgb0B.gb", "-cgb0BC.gb"]
                .iter()
                .any(|s| n.ends_with(s))
    }) else {
        return;
    };
    judge("SameSuite", cases, SAME_SUITE_FAILURES, |c| {
        run_until(&mut common::boot(&read(&c.path), false), 60 * 20, fibonacci)
    });
}

/// SameSuite's sound tests read the channels' output through PCM12 and
/// PCM34, sample by sample.
const SAME_SUITE_FAILURES: &[&str] = &[
    "apu/channel_1/channel_1_align.gb",
    "apu/channel_1/channel_1_align_cpu.gb",
    "apu/channel_1/channel_1_delay.gb",
    "apu/channel_1/channel_1_duty.gb",
    "apu/channel_1/channel_1_duty_delay.gb",
    "apu/channel_1/channel_1_freq_change.gb",
    "apu/channel_1/channel_1_freq_change_timing-cgbDE.gb",
    "apu/channel_1/channel_1_nrx2_glitch.gb",
    "apu/channel_1/channel_1_nrx2_speed_change.gb",
    "apu/channel_1/channel_1_restart.gb",
    "apu/channel_1/channel_1_restart_nrx2_glitch.gb",
    "apu/channel_1/channel_1_stop_div.gb",
    "apu/channel_1/channel_1_stop_restart.gb",
    "apu/channel_1/channel_1_sweep.gb",
    "apu/channel_1/channel_1_sweep_restart.gb",
    "apu/channel_1/channel_1_sweep_restart_2.gb",
    "apu/channel_1/channel_1_volume.gb",
    "apu/channel_1/channel_1_volume_div.gb",
    "apu/channel_2/channel_2_align.gb",
    "apu/channel_2/channel_2_align_cpu.gb",
    "apu/channel_2/channel_2_delay.gb",
    "apu/channel_2/channel_2_duty.gb",
    "apu/channel_2/channel_2_duty_delay.gb",
    "apu/channel_2/channel_2_freq_change.gb",
    "apu/channel_2/channel_2_nrx2_glitch.gb",
    "apu/channel_2/channel_2_nrx2_speed_change.gb",
    "apu/channel_2/channel_2_restart.gb",
    "apu/channel_2/channel_2_restart_nrx2_glitch.gb",
    "apu/channel_2/channel_2_stop_div.gb",
    "apu/channel_2/channel_2_stop_restart.gb",
    "apu/channel_2/channel_2_volume.gb",
    "apu/channel_2/channel_2_volume_div.gb",
    "apu/channel_3/channel_3_and_glitch.gb",
    "apu/channel_3/channel_3_delay.gb",
    "apu/channel_3/channel_3_extra_length_clocking-cgb0.gb",
    "apu/channel_3/channel_3_extra_length_clocking-cgbB.gb",
    "apu/channel_3/channel_3_first_sample.gb",
    "apu/channel_3/channel_3_freq_change_delay.gb",
    "apu/channel_3/channel_3_restart_delay.gb",
    "apu/channel_3/channel_3_restart_during_delay.gb",
    "apu/channel_3/channel_3_restart_stop_delay.gb",
    "apu/channel_3/channel_3_shift_delay.gb",
    "apu/channel_3/channel_3_shift_skip_delay.gb",
    "apu/channel_3/channel_3_stop_delay.gb",
    "apu/channel_3/channel_3_stop_div.gb",
    "apu/channel_3/channel_3_wave_ram_locked_write.gb",
    "apu/channel_3/channel_3_wave_ram_sync.gb",
    "apu/channel_4/channel_4_align.gb",
    "apu/channel_4/channel_4_delay.gb",
    "apu/channel_4/channel_4_equivalent_frequencies.gb",
    "apu/channel_4/channel_4_freq_change.gb",
    "apu/channel_4/channel_4_frequency_alignment.gb",
    "apu/channel_4/channel_4_lfsr.gb",
    "apu/channel_4/channel_4_lfsr15.gb",
    "apu/channel_4/channel_4_lfsr_15_7.gb",
    "apu/channel_4/channel_4_lfsr_7_15.gb",
    "apu/channel_4/channel_4_lfsr_restart.gb",
    "apu/channel_4/channel_4_lfsr_restart_fast.gb",
    "apu/channel_4/channel_4_volume_div.gb",
    "apu/div_trigger_volume_10.gb",
    "apu/div_write_trigger.gb",
    "apu/div_write_trigger_10.gb",
    "apu/div_write_trigger_volume.gb",
    "apu/div_write_trigger_volume_10.gb",
    "dma/hdma_lcd_off.gb",
    "dma/hdma_mode0.gb",
    "interrupt/ei_delay_halt.gb",
];

/// Blargg's tests that report through cartridge RAM. The sound and OAM bug
/// tests for the Game Boy run on it even where their header allows colour.
#[test]
fn blargg_singles() {
    let Some(cases) = cases("blargg", |n| n.contains("rom_singles/")) else {
        return;
    };
    judge(
        "Blargg",
        cases,
        &[
            "cgb_sound/rom_singles/03-trigger.gb",
            "cgb_sound/rom_singles/05-sweep details.gb",
            "cgb_sound/rom_singles/09-wave read while on.gb",
            "cgb_sound/rom_singles/12-wave.gb",
            "dmg_sound/rom_singles/03-trigger.gb",
            "dmg_sound/rom_singles/05-sweep details.gb",
            "dmg_sound/rom_singles/08-len ctr during power.gb",
            "dmg_sound/rom_singles/09-wave read while on.gb",
            "dmg_sound/rom_singles/10-wave trigger while on.gb",
            "dmg_sound/rom_singles/11-regs after power.gb",
            "dmg_sound/rom_singles/12-wave write while on.gb",
            "mem_timing-2/rom_singles/01-read_timing.gb",
            "mem_timing-2/rom_singles/02-write_timing.gb",
            "mem_timing-2/rom_singles/03-modify_timing.gb",
            "oam_bug/rom_singles/1-lcd_sync.gb",
            "oam_bug/rom_singles/2-causes.gb",
            "oam_bug/rom_singles/4-scanline_timing.gb",
            "oam_bug/rom_singles/5-timing_bug.gb",
            "oam_bug/rom_singles/7-timing_effect.gb",
            "oam_bug/rom_singles/8-instr_effect.gb",
        ],
        |c| {
            let dmg = c.name.starts_with("dmg_sound/") || c.name.starts_with("oam_bug/");
            run_until(&mut common::boot(&read(&c.path), dmg), 60 * 40, blargg)
        },
    );
}

/// Blargg's tests that report only on screen, compared with the bundle's
/// screenshots after the time it gives for each.
#[test]
fn blargg_screens() {
    const TESTS: &[(&str, &str, u32)] = &[
        (
            "cpu_instrs/cpu_instrs.gb",
            "cpu_instrs/cpu_instrs-dmg-cgb.png",
            31,
        ),
        (
            "instr_timing/instr_timing.gb",
            "instr_timing/instr_timing-dmg-cgb.png",
            1,
        ),
        ("halt_bug.gb", "halt_bug-dmg-cgb.png", 2),
        (
            "interrupt_time/interrupt_time.gb",
            "interrupt_time/interrupt_time-cgb.png",
            2,
        ),
        (
            "mem_timing/mem_timing.gb",
            "mem_timing/mem_timing-dmg-cgb.png",
            3,
        ),
    ];
    let Some(cases) = cases("blargg", |n| TESTS.iter().any(|t| t.0 == n)) else {
        return;
    };
    let root = common::rom_dir().join("gb/blargg");
    judge(
        "Blargg screens",
        cases,
        &["halt_bug.gb", "mem_timing/mem_timing.gb"],
        |c| {
            let (_, reference, seconds) = TESTS.iter().find(|t| t.0 == c.name).unwrap();
            screenshot(
                &mut common::boot(&read(&c.path), false),
                seconds * 60,
                &root.join(reference),
            )
        },
    );
}

/// The Mealybug Tearoom tests: register changes part way along a line,
/// compared with screenshots from a Game Boy.
#[test]
fn mealybug() {
    let root = common::rom_dir().join("gb/mealybug-tearoom-tests");
    let reference = |c: &Case| root.join(c.name.replace(".gb", "_dmg_blob.png"));
    let Some(cases) = cases("mealybug-tearoom-tests", |n| {
        n.starts_with("ppu/") && root.join(n.replace(".gb", "_dmg_blob.png")).is_file()
    }) else {
        return;
    };
    judge("Mealybug", cases, MEALYBUG_FAILURES, |c| {
        screenshot(&mut common::boot(&read(&c.path), false), 60, &reference(c))
    });
}

const MEALYBUG_FAILURES: &[&str] = &[
    "ppu/m2_win_en_toggle.gb",
    "ppu/m3_bgp_change.gb",
    "ppu/m3_bgp_change_sprites.gb",
    "ppu/m3_lcdc_bg_en_change.gb",
    "ppu/m3_lcdc_bg_map_change.gb",
    "ppu/m3_lcdc_obj_en_change.gb",
    "ppu/m3_lcdc_obj_en_change_variant.gb",
    "ppu/m3_lcdc_obj_size_change.gb",
    "ppu/m3_lcdc_obj_size_change_scx.gb",
    "ppu/m3_lcdc_tile_sel_change.gb",
    "ppu/m3_lcdc_tile_sel_win_change.gb",
    "ppu/m3_lcdc_win_en_change_multiple.gb",
    "ppu/m3_lcdc_win_en_change_multiple_wx.gb",
    "ppu/m3_lcdc_win_map_change.gb",
    "ppu/m3_obp0_change.gb",
    "ppu/m3_scx_high_5_bits.gb",
    "ppu/m3_scx_low_3_bits.gb",
    "ppu/m3_scy_change.gb",
    "ppu/m3_window_timing.gb",
    "ppu/m3_window_timing_wx_0.gb",
    "ppu/m3_wx_4_change.gb",
    "ppu/m3_wx_4_change_sprites.gb",
    "ppu/m3_wx_5_change.gb",
    "ppu/m3_wx_6_change.gb",
];
