---
title: NES
description: NES support, and its gaps.
sidebar:
  order: 2
---

Runs NTSC and PAL games on NROM, UxROM, CNROM, AxROM, GxROM, Color Dreams,
Camerica, MMC1 to MMC5, FME-7, VRC2, VRC4, VRC6 and Namco 163 boards.

Each section below lists what is implemented, then what isn't and why.

## Cartridges

| Board | State |
| --- | --- |
| NROM (0) | Supported |
| UxROM (2) | Supported |
| CNROM (3) | Supported |
| AxROM (7) | Supported |
| Color Dreams (11) | Supported |
| GxROM (66) | Supported |
| Camerica (71) | Supported, with Fire Hawk's nametable register |
| MMC1 (1) | Supported, including SUROM's 512 KiB of ROM, and SOROM's, SZROM's and SXROM's 16 or 32 KiB of save RAM |
| MMC3 (4) | Supported, as MMC3B/C; not MMC3A's IRQ behaviour, and MMC6 is treated as MMC3 |
| MMC5 (5) | Supported, with its sound, but for the gaps below |
| MMC2 (9) | Supported |
| MMC4 (10) | Supported, but tried with no game: only unit tests cover it |
| FME-7 (69) | Supported, with ROM or RAM at `$6000`, its interrupt and the 5B's sound |
| VRC2 (22, 23, 25), VRC4 (21, 23, 25) | Supported, with the VRC4's interrupt; the 2 KiB of RAM some boards have is 8 KiB, always on |
| VRC6 (24, 26) | Supported, with its interrupt, nametables in ROM and sound |
| Namco 163 (19) | Supported, with its interrupt, nametables in ROM, sound, and the sound chip's RAM, which some games save in |
| Every other mapper | Refused: the build stops with an error |

None of the games here is on a CNROM, AxROM, Color Dreams, GxROM, Camerica,
FME-7, VRC2, VRC4, VRC6 or Namco 163 board, so only unit tests and made up games
cover those. On some boards the ROM answers a write too, which ANDs the two. A
NES 2.0 submapper says which do. Without one, a CNROM's or a GxROM's does, and
the other boards' don't. A submapper also says which address lines a VRC2's or
VRC4's registers are on. Without one, those of all of its mapper's boards work,
on a VRC4.

iNES and NES 2.0 headers are read, with horizontal, vertical, single-screen and
four-screen mirroring. Boards get 8 KiB of save RAM at `$6000` (MMC5 boards 64
KiB, and some MMC1 boards 16 or 32, in banks), saved when the header says it has
a battery, as is the Namco 163's sound RAM, and 8 KiB of CHR RAM when they have
no CHR ROM. A ROM shorter than its header says is refused.

An iNES header doesn't say how much RAM an MMC1 board has, so the few dumps of
games with more than 8 KiB are listed, by their CRC-32: Koei's first games
(Nobunaga's Ambition, Romance of the Three Kingdoms and Genghis Khan), A Ressha
de Ikou, Final Fantasy I and II in one, Best Play Pro Yakyuu Special and
Dezaemon. A NES 2.0 header's sizes come before the list. None of these games has
been tried.
[Decision 26](https://github.com/8bitattic-com/hoist/blob/main/docs/decisions/0026-list-mmc1-boards-with-more-ram.md)
says why there is a list.

The mappers that aren't supported rule out, among others:

| Mapper | Games |
| --- | --- |
| BNROM (34) | Deadly Towers |
| RAMBO-1 (64) | Shinobi, Klax |
| VRC7, Namco 175 and 340 (210) | Many Konami and Namco Famicom games |
| TxSROM (118), TQROM (119) | Armadillo, Pro Sport Hockey, Pin\*Bot, High Speed |

Not implemented:

| Gap | Why not |
| --- | --- |
| The mappers above | Not done yet |
| MMC6's RAM protection | Not done yet. StarTropics and Zoda's Revenge read it wrongly, so their saves are likely broken |
| Which RAM chip has the battery | On SOROM and SZROM boards only the second 8 KiB does. All 16 KiB are saved |
| MMC3's IRQ counter clocked by real fetches | It is clocked from the pattern table settings, which is right for the usual layouts. Unusual ones can get a wrong or extra IRQ |
| NES 2.0's RAM sizes but for MMC1, and exponent sizes | Not done yet. ROMs using the exponent size notation fail to load |
| The size of an MMC5 board's RAM | Dumps don't say it reliably. A game sees 64 KiB, the most the chip can bank, so one that reads a bank its board lacks finds RAM rather than open bus |
| The MMC5's sound port in read mode (`$5010` bit 0) | No game is known to use it. The level then stays as it is |
| The MMC5A's timer and pins (`$5207`–`$520A`) and `$5800` | No game is known to need them: Just Breed writes `$5800`, which has nothing on it. They read as open bus |
| How the MMC5 watches the CPU's bus | It is taken to see `$2000` and `$2001` through their mirrors too, and to restart its line counter when the CPU takes an NMI, but not when a game reads `$FFFA` or `$FFFB` itself |
| Namco 175 and 340 games whose header says 163 | Many old dumps have the wrong number. They get the 163's registers, so the wrong nametables, and can't write their RAM |
| Trainers | Skipped rather than loaded at `$7000`, so old hacked dumps that need them fail |
| Boards without save RAM | Every board gets 8 KiB, even NROM and UxROM. A mislabelled dump without the battery bit loses its saves |

## Region

A game runs as on an NTSC console (60 frames a second) or a PAL one (50), with
that one's clocks, picture timing and sound rates. A NES 2.0 header says which.
Most dumps have an iNES header, which doesn't, so then it is in the ROM file's
name, as No-Intro has it: `Asterix (Europe).nes` is PAL. A game sold elsewhere
too, such as one named `(USA, Europe)`, is NTSC, and so is one whose name says
nothing. `hoist info` shows the region, and
[decision 25](https://github.com/8bitattic-com/hoist/blob/main/docs/decisions/0025-nes-region-from-the-files-name.md)
says why it is so.

Not implemented:

| Gap | Why not |
| --- | --- |
| Dendy timing | Not done yet. Games whose header asks for it run as NTSC |

## CPU

Implemented: all 151 official 6502 instructions and the 86 unofficial ones that
always do the same, without decimal mode as on the 2A03, with page-crossing and
branch cycles. NMI and IRQ are polled at the second-to-last cycle, and the
delayed I flag of `CLI`, `SEI` and `PLP` is modelled. OAM DMA and DMC DMA stall
the CPU.

Not implemented:

| Gap | Why not |
| --- | --- |
| The other 19 unofficial opcodes | 12 stop the CPU, and 7 depend on the chip or its temperature (`$8B`, `$93`, `$9B`, `$9C`, `$9E`, `$9F` and `$AB`). All stop the game with an error |
| Memory accesses on their own cycles, and dummy reads | Not done yet. Accesses happen at the end of each instruction, so cycle-exact raster code can be a cycle or two off, and games relying on a dummy read's side effect behave differently |
| NMI hijacking `BRK` or IRQ, and the delay after a taken branch that doesn't cross a page | Not done yet |
| DMC DMA's 1 to 4 cycle stall, and its stray read double-clocking the controller | It always stalls 4 cycles |
| OAM DMA timing | It copies at once, then stalls |
| Exact open bus | Unmapped reads return the address's high byte, with no decay |
| Reset | Reset is a power-on: RAM, VRAM and mapper registers are cleared, only save RAM is kept. Power-on state is fixed, with RAM zeroed and no PPU warm-up |

## Video

Implemented: timing per dot, 341 by 262 with the odd-frame skip (PAL: 341 by
312, without), V-blank flag and NMI timing, read suppression, and the scroll
registers copied at the right dots. Sprite 0 hit is at the exact dot. The
8-sprite limit, 8×16 sprites, left-edge clipping and the sprite priority quirk
are all modelled. On MMC2 and MMC4 boards, whose pattern banks switch after
particular tiles, a line makes every fetch the console does, in its order,
whether it shows or not. MMC5 boards have their extended attributes, fill mode,
vertical split and separate banks for 8×16 sprites. A PAL console's black border
covers the first line and two pixels at each side. The palette is generated from
the NTSC signal levels.

Not implemented:

| Gap | Why not |
| --- | --- |
| Changes the CPU makes part way along a line (scroll, mask, CHR bank switches) | Each line is drawn whole at its start. Splits between lines, like status bars and MMC3 IRQ splits, are exact |
| Mid-frame palette and greyscale changes | They apply once per frame, so the whole frame shows the final palette |
| Colour emphasis | Not done yet. Tints and flashes made with it don't show |
| The 8 bytes of sprite memory overwritten if `$2003` is 8 or more as drawing starts | Games set it to 0 before copying their sprites |
| Sprite overflow's scan bug | Overflow is idealised, and set a line late |
| The colour shown while rendering is off, `$2007` accesses and `$2004` reads during rendering, OAM decay | Not done yet |
| RGB palettes for VS System and PlayChoice; the PAL chip's slightly different hues | Not done yet |
| The PAL chip's refresh of sprite memory, from 24 lines into V-blank | Games copy their sprites before it |
| Overscan crop | The full 256×240 is shown, so the top and bottom 8 lines TVs hide are visible |

## Audio

Implemented: both pulse channels with sweep, the triangle, noise and DMC, the
frame counter in both modes with its IRQ, each at the region's rates, and the
non-linear mixer. The MMC5's two pulse channels and its 8-bit level are mixed
in. Output is 48 kHz mono.

The VRC6's two pulses and sawtooth are mixed in, a pulse as loud as the
console's. The Sunsoft 5B's three square waves, noise and envelope are mixed in
too, as loud as they were measured to be: a wave is 2.4 dB below the console's
loudest pulse at volume 12, and 3 dB more or less for each step.

The Namco 163's eight channels are mixed at once, where the chip puts out one at
a time: that whines when all are on. How loud they are differs by board, and
only a NES 2.0 submapper says it. Without one, a channel is 6 times as loud as
the console's pulse, when it is alone.

Not implemented:

| Gap | Why not |
| --- | --- |
| Expansion audio (FDS, VRC7) | Their boards aren't supported |
| The 5B amplifier's compression | Not done yet. Several loud channels at once come out louder than on hardware |
| The output low-pass | Not done yet. The sound is brighter than hardware |
| DMC start delay after a `$4015` write; the frame counter's power-on state | DMC starts at once, and the frame counter starts at 0 |

## Input and accessories

Implemented: two standard controllers, and the Four Score, which has a plug for
each port: the first brings controllers 1 and 3, the second 2 and 4, each with
the signature games know it by. Gauntlet II lets four players in with it.
Controllers can be unplugged through the module interface, and an empty port
reads 0s.

Not implemented:

| Gap | Why not |
| --- | --- |
| Zapper (Duck Hunt, Hogan's Alley), Power Pad, Arkanoid controller, R.O.B., Famicom microphone | Not done yet |
| The Four Score's turbo buttons and its switch for two players | Not done yet. It always has four |
| Famicom Disk System, VS System, PlayChoice-10 | Not done yet. VS dumps on supported boards boot, but with wrong colours and no coin input |

## Compiled code

The build finds code from the NMI, reset and IRQ vectors in the banks mapped at
power-on (on boards that switch 32 KiB at a time, those of every bank that has
some), from the game's labels and from what
[play found](../guides/playing.md#misses). It resolves indirect jumps whose targets
are constant and, in games without labels from a disassembly, reads jump tables
after dispatch routines (like Super Mario Bros.' `JumpEngine`). An unofficial
opcode where a table points is taken for data. Code in RAM is compiled from the
256-byte pages of RAM modules keep of it, a routine at a time, with most
operands read live so self-modifying code works; it runs only where RAM holds
the routine's opcodes, branch offsets and the pointers of its indirect jumps.
Anything the build missed runs on the interpreter: slower, never wrong.

Not compiled until play finds it, so run on the interpreter at first:

- Code in RAM.
- Code in switchable banks that no label reached. There is no bank tracking:
  discovery follows code within its own window, into those that switch together
  with it and into windows the board keeps fixed.
- Code behind jump tables, in games with labels from a disassembly.
- Code called in a fixed window that the game sets up unusually. MMC1 is assumed
  to keep the last bank at `$C000` (of the code's own half, on 512 KiB boards),
  MMC3 and VRC4 not to have the banks at `$8000` and `$C000` swapped, and MMC5
  to have the ROM's last bank at `$E000`.

Never compiled:

- Code that keeps rewriting its opcodes, branch offsets or indirect jumps'
  pointers (other patched operands are read as the code runs, so they don't
  count): a module keeps at most 16 copies of a page, and where more than 8
  versions of a routine were at one place, the build compiles only the
  instructions they agree on.
- An instruction whose operand runs past the end of an 8 KiB window into one
  that switches separately, whose bytes can change: at `$BFFF` on MMC1, at
  `$9FFF` and `$BFFF` on MMC3, at `$9FFF`, `$BFFF` and `$DFFF` on MMC5, and at
  `$7FFF`, `$9FFF` and `$BFFF` on FME-7 and Namco 163, at `$9FFF` and `$BFFF` on
  VRC4, and at `$BFFF` on VRC6.

Compiled code reads the windows that switch with its own, and those the board
keeps fixed, straight from the ROM. On MMC1 and MMC5 boards none is fixed, which
costs some speed.

## Testing

`scripts/fetch-test-roms.sh nes` fetches the test ROMs, and
`cargo test --release -p hoist-nes -p hoist-isa-6502` runs them.

| Suite | Passing |
| --- | --- |
| nestest | Cycle for cycle, official and unofficial opcodes |
| Blargg `instr_test-v5` | The official opcodes |
| Blargg `cpu_timing_test6`, `ppu_vbl_nmi`, `oam_read`, `sprite_hit_tests_2005`, `apu_test` 1–8, `mmc3_test_2` 1–5 (6 is for the MMC3A) | All |

Unit tests cover the region a name and a header give, each region's frame length
and frame counter, headers and banks (SUROM's too), MMC2's and MMC4's switches
as a line is drawn, the MMC5's banks, RAM, line counter, tiles, split and sound,
the banks and bus conflicts of the boards with one register, instructions that
cross banks, the unofficial opcodes nestest doesn't have, the vectors of 32 KiB
banks, the FME-7's banks, interrupt and sound, the VRC2's, VRC4's and VRC6's
banks and interrupt, the VRC6's sound, the Namco 163's banks, interrupt, sound
and RAM, the generated palette, an unplugged controller, the Four Score, and the
interpreter's timing inside a compiled game.

Not tested: `cpu_interrupts_v2`, dummy reads, sprite overflow, PPU open bus,
mid-frame palette changes and emphasis, mid-line effects, the mixer, PAL timing
within a frame (the free suites are for NTSC), DMC DMA conflicts, the rest of
MMC1, and battery saves.

Compiled code is compared with the interpreter on nestest, the CPU, MMC3 and
`ppu_vbl_nmi` ROMs, and made up games: two that change their code in RAM, on MMC3
and MMC5 boards, one of interrupts and sound for each region, and one for each
board but NROM and MMC2 to MMC5, which writes its registers over and over and
runs code in every bank, with its interrupt on. One more has every unofficial
opcode, in ROM and in RAM, and another reads the controllers. See
[Testing](../guides/tests.md#comparing-compiled-code-with-the-interpreter).
`crates/runtime/module/examples/diff.rs` does the same with one game.
