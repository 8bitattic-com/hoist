---
title: Super NES
description: Super NES support, and its gaps.
sidebar:
  order: 3
---

Runs LoROM, HiROM and ExHiROM cartridges without coprocessors, NTSC and
PAL. The region comes from the cartridge header.

The library holds two games: A Link to the Past (LoROM) and Super Bomberman
3 (HiROM, PAL). No ExHiROM game has been tested.

## Cartridges

The layout is detected by scoring the three possible header locations, and
a 512-byte copier header is ignored. Save RAM is mirrored by its size, so
anti-piracy checks on its size behave. It is saved when the header says it
has a battery.

**Every coprocessor is refused**: the build stops with an error. That rules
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

The Super Game Boy and Satellaview are refused too.

Other gaps:

- **No real-time clock.**
- **ROMs whose size isn't a power of two mirror wrongly**: a 1.5 MiB ROM
  should repeat its last 512 KiB, but here the mirror wraps to the start.
  Only games that read through the mirror are affected.
- **Interleaved copier formats** (`.swc`, `.fig`, split files) aren't
  recognised.
- **The region can't be overridden.** Destination codes other than Japan,
  North America, South Korea, Canada and Brazil run at 50 Hz.

## CPU

Every 65816 instruction, including decimal mode and block moves, timed in
master clocks with each memory access charged by its region (and FastROM
when the game turns it on). Also supported: NMI, the H, V and HV timer
IRQs, `WAI`, and the multiply and divide registers.

Gaps:

- **No DRAM refresh.** The CPU gets about 3% more time per frame than on
  hardware, so games that slow down on hardware may slow down less.
- **Every line is the same length**: no long dots, short NTSC line or extra
  interlace line, so H and V counter reads and IRQ positions can be a few
  dots off.
- **An instruction's memory accesses come after its internal cycles**, and
  interrupts are checked after the whole instruction. Only cycle-exact
  raster code notices.
- **Multiply and divide finish at once**, so reading early gets the final
  result, not a partial one.
- **Open bus is approximate**: unmapped reads return the last I/O value,
  not the last byte on the bus.
- **Reset is a power-on**: it keeps battery RAM but clears WRAM, VRAM and
  the rest, so games that detect a warm boot see a cold one.
- `STP` stops the game with an error. `$2137` latches the counters even when
  `$4201` says not to.

## DMA and HDMA

All 8 channels and transfer patterns, both directions, HDMA direct and
indirect, with the CPU stalled while they run. HDMA can interrupt a DMA in
progress.

Gaps: the transfer overheads are fixed approximations, HDMA table reads cost
the same whatever the memory speed, and the edge cases where HDMA and DMA
on the same channel conflict aren't modelled.

## Video

Drawn a line at a time. Supported: modes 0–7, 16×16 tiles, offset-per-tile,
mode 7 with the hardware's rounding and EXTBG, mosaic, both windows, full
colour math, brightness, forced blank, and sprites in every size with the
32-per-line and 34-tile limits. Changes between lines, from HDMA or IRQs,
take effect.

Gaps:

- **Hi-res is drawn at half width.** Modes 5 and 6 are drawn 256 pixels wide
  from every other column of their 512, main screen only, so hi-res text
  loses half its columns.
- **No interlace**: 448-line screens show one field at half height.
- **No pseudo-hires**: games that blend the main and sub screens this way
  show only the main screen.
- **The 239-line mode is cut off**: the picture is always 224 lines, so the
  bottom 15 are lost. PAL games use this mode more often.
- **No mid-line changes**: a write part way along a line applies to the
  whole line (Air Strike Patrol's effects).
- **VRAM, OAM and CGRAM writes aren't blocked during display**, so a game
  that writes late shows fewer glitches than on hardware, or different ones.
- **Sprite overflow flags** are only set on lines drawn with sprites on.
- Brightness is a linear scale.

## Audio

The SPC700 runs every instruction with its timers. The DSP runs per sample
at 32 kHz: BRR decoding, ADSR and every GAIN mode, noise, pitch modulation,
and echo with its FIR filter. The APU is caught up exactly before every
port access from the CPU.

Gaps:

- **The boot ROM is emulated, not run.** Games that upload with the standard
  protocol work, including re-entering the loader. Uploaders that read the
  boot ROM's bytes or depend on its exact timing may hang.
- **Interpolation uses an approximate Gaussian table**, so tones differ
  slightly from hardware.
- **Register writes take effect at the next sample**, and SPC700 timers
  advance after each instruction, not within it.
- **The APU runs at exactly 1.024 MHz**, where real consoles run about 0.1%
  fast.
- **No output filter**, so the sound is brighter than on hardware.

## Input

Two standard controllers, with the automatic read at V-blank.

Gaps:

- **The test host drives one controller**, and recordings hold one, so in
  practice play is single-player.
- **No multitap**: no 3 to 5 player modes (Super Bomberman 3).
- **No mouse, Super Scope or Justifier** (Mario Paint, Super Scope 6,
  Yoshi's Safari).
- The automatic read fills its registers at once, and doesn't empty the
  serial shift, so games that mix automatic and manual reads can misread.

## Compiled code

The build finds code from the reset, NMI and IRQ vectors, tracking the
accumulator and index widths and emulation mode through `REP`, `SEP`, `XCE`,
`PHP`/`PLP` and calls. It reads `jmp (abs,x)` and `jsr (abs,x)` tables,
and finds tables behind dispatch routines by running them in a sandbox.
Anything the build missed runs on the interpreter, which is slower but
exact.

Gaps:

- **Code in RAM is never compiled**, even if a recording ran it. It always
  runs on the interpreter.
- **Code run through a ROM mirror** beyond the ROM's own extent is never
  compiled.
- **Discovery stops where it can't tell the CPU mode**, and doesn't follow
  pointers built at run time, code after `BRK`, `COP`, `WDM` or `STP`, or
  the emulation-mode interrupt vectors. Recordings teach these.
- **A build fails** if discovery finds more instructions than a quarter of
  the ROM's size, rather than compiling less.

## Testing

- gilyon's `cputest-full` and `spctest` pass, covering every 65816 and
  SPC700 instruction. They check results and flags, not cycle timing.
- Unit tests cover the PPU (scroll, VRAM and OAM access, mode 7, sprites,
  windows, colour math, offset-per-tile), cartridge mapping, the APU boot
  protocol and timers, and the DSP.
- All of these run on the interpreter. Compiled code is compared with the
  interpreter by hand, per game, with `crates/runtime/module/examples/diff.rs`.
- Not tested: DMA and HDMA, IRQ and NMI timing, the automatic controller
  read, ExHiROM and PAL timing. There are no timing or PPU test ROMs.
