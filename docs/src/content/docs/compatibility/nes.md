---
title: NES
description: NES support, and its gaps.
sidebar:
  order: 2
---

Runs NTSC games on NROM, UxROM, MMC1 and MMC3 boards.

The library holds five games: Super Mario Bros. (NROM), Castlevania
(UxROM), The Legend of Zelda (MMC1), Super Mario Bros. 3 and Kirby's
Adventure (both MMC3).

## Cartridges

| Board | State |
| --- | --- |
| NROM (0) | Supported |
| UxROM (2) | Supported |
| MMC1 (1) | Supported, including SUROM's 512 KiB; not SOROM or SXROM save RAM banking |
| MMC3 (4) | Supported, as MMC3B/C; not MMC3A's IRQ behaviour, and MMC6 is treated as MMC3 |
| Every other mapper | Refused: the build stops with an error |

iNES and NES 2.0 headers are read, with horizontal, vertical,
single-screen and four-screen mirroring. Boards get 8 KiB of save RAM at
`$6000`, saved when the header says it has a battery, and 8 KiB of CHR RAM
when they have no CHR ROM.

**Mappers that aren't supported** rule out, among others:

| Mapper | Games |
| --- | --- |
| CNROM (3) | Gradius, Arkanoid, Paperboy, Solomon's Key |
| AxROM (7) | Battletoads, Marble Madness, Wizards & Warriors, R.C. Pro-Am, Solstice |
| MMC2 (9) | Mike Tyson's Punch-Out!! |
| MMC5 (5) | Castlevania III, Uncharted Waters, Just Breed |
| MMC4 (10) | Fire Emblem |
| GxROM (66) | Super Mario Bros. / Duck Hunt |
| Camerica (71) | Micro Machines, Fire Hawk |
| BNROM (34) | Deadly Towers |
| RAMBO-1 (64) | Shinobi, Klax |
| FME-7 (69) | Batman: Return of the Joker, Gimmick! |
| VRC2, 4, 6, 7, Namco 163 | Many Konami and Namco Famicom games |
| TxSROM (118), TQROM (119) | Armadillo, Pro Sport Hockey, Pin\*Bot, High Speed |

Other gaps:

- **MMC6 is treated as MMC3**, so StarTropics and Zoda's Revenge read its RAM
  protection bits wrongly. Their saves are likely broken.
- **SOROM and SXROM** boards (Koei games such as Nobunaga's Ambition) get 8
  KiB of save RAM instead of 16 or 32 KiB.
- **MMC3's IRQ counter** is clocked from the pattern table settings, not from
  real fetches. That is right for the usual layouts, but unusual ones can
  get a wrong or extra IRQ.
- **NES 2.0 is only partly read**: the submapper, RAM sizes and region are
  ignored, and ROMs using the exponent size notation fail to load.
- **Trainers** are skipped rather than loaded at `$7000`, so old hacked dumps
  that need them fail.
- **Every board has save RAM**, even NROM and UxROM, which have none on
  hardware. Saves are always 8 KiB, and a mislabelled dump without the
  battery bit loses its saves.

## CPU

All 151 official 6502 instructions, without decimal mode as on the 2A03,
with page-crossing and branch cycles. NMI and IRQ are polled at the
second-to-last cycle, and the delayed I flag of `CLI`, `SEI` and `PLP` is
modelled. OAM DMA and DMC DMA stall the CPU.

Gaps:

- **Unofficial opcodes stop the game with an error.** A few licensed games
  use them, as do many homebrew and unlicensed ones.
- **Memory accesses happen at the end of each instruction**, not on their
  real cycles, and dummy reads aren't modelled. Cycle-exact raster code can
  be a cycle or two off, and games relying on a dummy read's side effect
  behave differently.
- **Interrupt edge cases are missing**: NMI hijacking `BRK` or IRQ, and the
  delay after a taken branch that doesn't cross a page.
- **DMC DMA always stalls 4 cycles**, where hardware takes 1 to 4, and its
  stray read never double-clocks the controller.
- **OAM DMA copies at once**, then stalls.
- **Open bus is approximate**: unmapped reads return the address's high
  byte, with no decay.
- **Reset is a power-on**: RAM, VRAM and mapper registers are cleared, only
  save RAM is kept. Power-on state is fixed, with RAM zeroed and no PPU
  warm-up.

## Video

Timed per dot, 341 by 262, with the odd-frame skip, V-blank flag and NMI
timing, read suppression, and the scroll registers copied at the right dots.
Sprite 0 hit is at the exact dot. The 8-sprite limit, 8×16 sprites,
left-edge clipping and the sprite priority quirk are all modelled. The
palette is generated from the NTSC signal levels.

Gaps:

- **Each line is drawn whole at its start**, so changes part way along a
  line (scroll, mask, CHR bank switches) aren't seen. Splits between lines,
  like status bars and MMC3 IRQ splits, are exact.
- **The palette and greyscale apply once per frame**: mid-frame palette
  changes are lost, and the whole frame shows the final palette.
- **Colour emphasis is ignored**, so tints and flashes made with it don't
  show.
- **Sprite overflow is idealised**, without the hardware's scan bug, and is
  set a line late.
- **Smaller quirks are missing**: the colour shown while rendering is off,
  `$2007` access during rendering, `$2004` reads, OAM decay.
- **NTSC only**: no PAL or Dendy timing, so PAL releases run fast with high
  music, and no RGB palettes for VS System or PlayChoice.
- **No overscan crop or aspect correction**: the full 256×240 is shown with
  square pixels, so the top and bottom 8 lines TVs hide are visible, and the
  picture is about 12% narrower than on a TV.

## Audio

Both pulse channels with sweep, the triangle, noise and DMC, the frame
counter in both modes with its IRQ, and the non-linear mixer. Output is
48 kHz mono. Blargg's `apu_test` 1–8 pass.

Gaps:

- **No expansion audio** (FDS, VRC6, VRC7, MMC5, Namco 163, Sunsoft 5B), as
  their boards aren't supported.
- **NTSC rates only**, so PAL games play at the wrong pitch and tempo.
- **No output low-pass**, so the sound is brighter than hardware.
- Small timing simplifications: DMC starts at once after a `$4015` write,
  and the frame counter starts at 0 on power-on.

## Input and accessories

Two standard controllers in the runtime.

Gaps:

- **Player 2 can't be used**: the test host drives one controller, and
  recordings hold one.
- **No Zapper** (Duck Hunt, Hogan's Alley), **Four Score**, Power Pad,
  Arkanoid controller, R.O.B. or Famicom microphone.
- **No Famicom Disk System, VS System or PlayChoice-10.** VS dumps on
  supported boards boot, but with wrong colours and no coin input.

## Compiled code

The build finds code from the NMI, reset and IRQ vectors in the banks
mapped at power-on, from the library's labels and from recordings. It
resolves indirect jumps whose targets are constant, reads jump tables after
dispatch routines (like Super Mario Bros.' `JumpEngine`) and tables seen in
play. Code in RAM is compiled if a recording ran it, with its operands read
live so self-modifying code works. Anything the build missed runs on the
interpreter, which is slower but exact.

Gaps:

- **No bank tracking**: discovery follows code within its own 8 KiB window
  and into windows the board keeps fixed. Code in switchable banks comes
  only from recordings and labels.
- **Fixed windows are assumed from the usual setup**: MMC1 with the last
  bank at `$C000`, MMC3 in PRG mode 0. Games using other modes get less
  found statically.
- **MMC1 code never reads other windows straight from the ROM**, which costs
  speed only.
- **Known issue**: an instruction whose operand runs past the end of an
  8 KiB window into a switchable one is compiled with `0x02` in place of the
  operand bytes. This can happen at `$9FFF` on UxROM and MMC1, `$DFFF` on
  MMC1, and `$9FFF` and `$BFFF` on MMC3. The interpreter is unaffected.

## Testing

- nestest passes cycle for cycle over the official opcodes.
- Blargg's `ppu_vbl_nmi`, `oam_read`, `mmc3_test_2` 1–5, `instr_test-v5`
  (official opcodes), `apu_test` 1–8, `sprite_hit_tests_2005` and
  `cpu_timing_test6` pass.
- All of these run on the interpreter. Compiled code is compared with the
  interpreter by hand, per game, with `crates/runtime/module/examples/diff.rs`.
- Not tested: unofficial opcodes, `cpu_interrupts_v2`, dummy reads, sprite
  overflow, PPU open bus, palettes and emphasis, mid-line effects, the
  mixer, DMC DMA conflicts, MMC1 and UxROM specifics, and battery saves.
