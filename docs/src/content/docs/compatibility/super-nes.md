---
title: Super NES
description: Super NES support, and its gaps.
sidebar:
  order: 3
---

Runs LoROM, HiROM and ExHiROM cartridges without coprocessors, NTSC and PAL.
The region comes from the cartridge header. A file without a believable header
is refused. No ExHiROM game has been tested.

Each section below lists what is implemented, then what isn't and why.

## Cartridges

The layout is detected by scoring the three possible header locations, and
a 512-byte copier header is ignored. Save RAM is mirrored by its size, so
anti-piracy checks on its size behave. It is saved when the header says it
has a battery.

Every coprocessor is refused: the build stops with an error. That rules
out, among others:

| Chip | Games |
| --- | --- |
| DSP-1 | Super Mario Kart, Pilotwings, Super Air Diver, Ballz 3D |
| DSP-2, DSP-3, DSP-4 | Dungeon Master, SD Gundam GX, Top Gear 3000 |
| Super FX | Star Fox, Stunt Race FX, Vortex, Yoshi's Island, Doom, Winter Gold |
| SA-1 | Super Mario RPG, Kirby Super Star, Kirby's Dream Land 3 |
| S-DD1 | Star Ocean, Street Fighter Alpha 2 |
| SPC7110 | Far East of Eden Zero, Momotarou Dentetsu Happy |
| Cx4 | Mega Man X2, Mega Man X3 |
| OBC1, ST010, ST011, ST018 | Metal Combat, F1 ROC II, the Morita Shogi games |
| S-RTC | Daikaijuu Monogatari II |

Not implemented:

| Gap | Why not |
| --- | --- |
| The coprocessors above, the Super Game Boy and Satellaview | Not done yet |
| Mirroring of ROMs whose size isn't a power of two | Not done yet. A 1.5 MiB ROM should repeat its last 512 KiB, but here the mirror wraps to the start. Only games that read through the mirror are affected |
| Interleaved dumps (some `.swc` and `.fig` files) and split files | Not done yet |
| Overriding the region | Not done yet. Destination codes other than Japan, North America, South Korea, Canada and Brazil run at 50 Hz |

## CPU

Implemented: every 65816 instruction, including decimal mode and block
moves, timed in master clocks with each memory access charged by its region
(and FastROM when the game turns it on). Also NMI, the H, V and HV timer
IRQs, `WAI`, and the multiply and divide registers.

Not implemented:

| Gap | Why not |
| --- | --- |
| DRAM refresh | Not done yet. The CPU gets about 3% more time per frame than on hardware, so games that slow down on hardware may slow down less |
| Lines of different lengths (long dots, the short NTSC line, the extra interlace line) | Not done yet. H and V counter reads and IRQ positions can be a few dots off |
| Memory accesses interleaved with internal cycles, and interrupts checked within an instruction | An instruction's accesses come after its internal cycles, and interrupts are checked after the whole instruction. Only cycle-exact raster code notices |
| Multiply and divide taking time | They finish at once, so reading early gets the final result, not a partial one |
| Exact open bus | Unmapped reads return the last I/O value, not the last byte on the bus |
| Reset | Reset is a power-on: it keeps save RAM but starts WRAM, VRAM and the rest over, so games that detect a warm boot see a cold one |
| `STP`; `$4201` gating the `$2137` latch | `STP` stops the game with an error, and `$2137` always latches the counters |

## DMA and HDMA

Implemented: all 8 channels and transfer patterns, DMA in both directions, HDMA
direct and indirect, with the CPU stalled while they run. HDMA can interrupt
a DMA in progress.

Not implemented:

| Gap | Why not |
| --- | --- |
| Exact transfer overheads | Fixed approximations |
| HDMA from the picture chip to memory | Not done yet. HDMA always writes to the chip |
| HDMA and DMA conflicting on the same channel | Not done yet |

## Video

Implemented, a line at a time: modes 0–7, 16×16 tiles, offset-per-tile, mode 7
with the hardware's rounding and EXTBG, direct colour, mosaic, both windows,
full colour math, brightness, forced blank, and sprites in every size with the
32-per-line and 34-tile limits. Changes between lines, from HDMA or IRQs, take
effect.

Lines are drawn eight pixels at a time, on all the module's threads. With more
than one, lines wait to be drawn many at once, each from the registers, palette
and sprites as they were on it, so the picture is the same on any number of
threads. A test draws random pictures this way and with a plain renderer that
works out one pixel at a time, and compares the two.

Not implemented:

| Gap | Why not |
| --- | --- |
| Hi-res at full width | Not done yet. Modes 5 and 6 are drawn 256 pixels wide from every other column of their 512, main screen only, so hi-res text loses half its columns |
| Interlace | Not done yet. A 448-line picture shows only its top 224 lines |
| Pseudo-hires | Not done yet. Games that blend the main and sub screens this way show only the main screen |
| The 239-line mode | The picture is always 224 lines, so the bottom 15 are lost. PAL games use this mode more often |
| Changes part way along a line | Lines are drawn whole: a write part way along a line applies to the whole line (Air Strike Patrol's effects) |
| VRAM, OAM and CGRAM blocked during display | Not done yet. A game that writes late shows fewer glitches than on hardware, or different ones |
| Sprite overflow flags on lines drawn without sprites | Not done yet |
| Brightness on the hardware's curve | It is a linear scale |

## Audio

Implemented: the SPC700 runs every instruction with its timers. The DSP
runs per sample at 32 kHz: BRR decoding, ADSR and every GAIN mode, noise,
pitch modulation, and echo with its FIR filter. Output is 32 kHz stereo. The
APU is caught up exactly before every port access from the CPU.

Not implemented:

| Gap | Why not |
| --- | --- |
| The boot ROM | It is emulated, not run. Games that upload with the standard protocol work, including re-entering the loader. Uploaders that read the boot ROM's bytes or depend on its exact timing may hang |
| Exact Gaussian interpolation | The table is approximate, so tones differ slightly from hardware |
| Register writes and SPC700 timers within an instruction or sample | Writes take effect at the next sample, and timers advance after each instruction |
| The APU's real clock | It runs at exactly 1.024 MHz, where real consoles run about 0.1% fast |
| The output filter | Not done yet. The sound is brighter than on hardware |

## Input

Implemented: two standard controllers, and the Super Multitap in the second
port, whose four pads are players 2 to 5, with the automatic read at V-blank.
Super Bomberman 3 lets five players in with it. Controllers can be unplugged
through the module interface, and an empty port reads 0s, without a pad's
signature.

Not implemented:

| Gap | Why not |
| --- | --- |
| A Super Multitap in the first port, and its switch for two players | Not done yet. Most games look for it in the second |
| Mouse, Super Scope, Justifier (Mario Paint, Super Scope 6, Yoshi's Safari) | Not done yet |
| The automatic read's timing and the serial shift | It always starts 130 clocks into V-blank (32 to 95 dots in on hardware), fills its registers as it starts and doesn't empty a pad's shift (it does a Super Multitap's), so games that mix automatic and manual reads can misread |

## Compiled code

The build finds code from the reset vector and the native-mode NMI and IRQ
vectors, the game's labels, and what [play found](../guides/playing.md#misses),
tracking the accumulator and index widths and emulation mode through `REP`,
`SEP`, `XCE`, `PHP`/`PLP` and calls. It reads `jmp (abs,x)` and `jsr (abs,x)`
tables, and finds tables behind dispatch routines by running them in a sandbox.
Code in RAM is compiled from the 256-byte pages of RAM modules keep of it, a
routine for each mode it ran in, and runs only in that mode and where RAM holds
the routine's bytes. Anything the build missed runs on the interpreter: slower,
never wrong.

Not compiled until play finds it, so run on the interpreter at first:

- Code in RAM.
- Code discovery can't reach on its own: where it can't tell the CPU mode,
  behind pointers built at run time, after `BRK`, `COP`, `WDM` or `STP`, and
  at the emulation-mode interrupt vectors.

Never compiled:

- The sound program, which the SPC700 runs: the interpreter is fast enough for it.
- Code that rewrites itself: a module keeps at most 16 copies of a page,
  and where more than 8 versions of a routine were at one place, the build
  compiles only the instructions they agree on.
- Code run through a ROM mirror beyond the ROM's own extent.

A build fails if discovery finds more instructions than a quarter of the
ROM's size, rather than compiling less.

## Testing

`scripts/fetch-test-roms.sh snes` fetches the test ROMs, and
`cargo test --release -p hoist-snes` runs them.

| Suite | Passing |
| --- | --- |
| gilyon `cputest-full` (every 65816 instruction) | All: results and flags, not cycle timing |
| gilyon `spctest` (every SPC700 instruction) | All: results and flags, not cycle timing |

Unit tests cover finding code, the header, the PPU (scroll, VRAM and OAM
access, mode 7, sprites, windows, colour math, offset-per-tile), cartridge
mapping, the APU boot protocol and timers, the DSP, the H/V timer's IRQs, and the
Super Multitap.
Not tested: DMA and HDMA, NMI timing, ExHiROM and
PAL timing; there are no timing or PPU test ROMs.

Compiled code is compared with the interpreter on both test ROMs and on three
made up games: one that changes its code in RAM, by its own stores, DMA, HDMA and
an interrupt, one of timer interrupts, `WAI` and turning interrupts off, and one
that reads the controllers: see
[Testing](../guides/tests.md#comparing-compiled-code-with-the-interpreter).
`crates/runtime/module/examples/diff.rs` does the same with one game.
