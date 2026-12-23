---
title: PlayStation
description: PlayStation support, and its gaps.
sidebar:
  order: 4
---

NTSC and PAL, with discs as bin/cue, and games on several discs. The
console is the disc's region: a European disc runs on a PAL console, at 50
frames a second.

The module runs on the console's own BIOS, which it embeds. The disc stays
outside the module: the host supplies its sectors as the game reads them,
16 at a time, and the module keeps the last 1024. See
[Building a game](../guides/building.md#playstation).

Each section below lists what is implemented, then what isn't and why.

## Discs

Implemented: cue sheets with raw 2352-byte tracks (`MODE1/2352`,
`MODE2/2352`, `AUDIO`), with pregaps held in the track's file (`INDEX 00`)
or added by `PREGAP` and `POSTGAP` lines. Added gaps read as silence.
The drive reports a position in a pregap as the next track's index 0, as
the subchannel does: Tomb Raider seeks into one to start its music.

A game on several discs is one module, which starts with the first disc
in. Changing discs opens the lid for 2.5 seconds, then closes it on the
next disc, which spins up for a second, as DuckStation does: Metal Gear
Solid checks for its next disc only once the lid has been open a while.
Opening the lid stops the drive with an error, the status shows it open
until the game asks with it closed, and commands that need a disc fail
while it is open. The lid can also be left open.

Not implemented:

| Gap | Why not |
| --- | --- |
| Indexes after `INDEX 01` | Not done yet. The subchannel reports index 1 to the end of the track |
| A `PREGAP` on the first track other than the 2-second lead-in | It would move the file system: the cue sheet is refused |
| Japanese discs on a US BIOS | The drive reports the disc's region from its licence text, so a US BIOS such as SCPH-1001 refuses them. A Japanese BIOS should work; untested |
| Sub-channel data (LibCrypt) | Not done yet. European games protected by it (from 1998 on) fail its checks |
| Reading sectors without pausing | While the host reads sectors, a frame pauses part way. Emulated timing is unaffected, but play can stutter |

## CPU

Implemented: every R3000A instruction games use, including the unaligned
loads and stores, with the branch delay slot. Interrupt, syscall and break
exceptions work, and so does the 1 KiB scratchpad. Instructions for the
missing COP1 and COP3, loads and stores of COP0, and COP0 and COP2
operations that don't exist do nothing, as on a console. Instructions cost one
cycle, with extra for multiply, divide, and loads by region. Code in RAM
that changes is caught word by word, so compiled code never runs stale.

Not implemented:

| Gap | Why not |
| --- | --- |
| Load delay slots | Not done yet. An instruction right after a load sees the new value, not the old one. Rare in compiled C; hand-written assembly may break |
| The reserved instruction exception | Not done yet. Instructions that don't exist stop the game with an error, as do `SYSCALL`, `BREAK` and illegal words in a delay slot; a jump in a delay slot is ignored |
| Overflow traps on `ADD`, `ADDI` and `SUB`; address errors | Not done yet. Unaligned accesses are silently aligned |
| The instruction cache | Not done yet. Code always runs as if cached, so CPU-bound scenes may run faster than on hardware |
| Multiply and divide stalling only when read; wait states from the memory control registers | Multiply and divide stall up front for their full time, and wait states are fixed |
| COP0 breakpoints and the coprocessor-usable bits | Not done yet. A coprocessor works with its bit clear, with no coprocessor-unusable exception; games keep the ones they use on |

## GTE

Implemented: all 22 documented commands, with the overflow and saturation
flags, the hardware's divide with its table, and its known quirks.

Not implemented:

| Gap | Why not |
| --- | --- |
| The CPU running on while a command works | Each command stalls the CPU for a fixed time at once, so GTE-heavy scenes cost a little more CPU time |
| Undocumented command numbers | They do nothing |

## GPU

Implemented: a software rasteriser at native resolution, with flat,
Gouraud, textured and semi-transparent triangles, quads, lines and
rectangles; 4-, 8- and 15-bit textures with the texture window; all four
semi-transparency modes; dithering; the mask bit; the drawing area and
offset; flipped textured rectangles (the later GPU's E1 bits 12 and 13,
which is the GPU the console reports); VRAM fills, copies, uploads and
downloads. The display has every
width, 480i, and 24-bit colour, and shows as much of each line and as many
lines as the game's display ranges cover.

Not implemented:

| Gap | Why not |
| --- | --- |
| Drawing and DMA taking time | They are instant, and the GPU always reports ready, so scenes that would overload the hardware run smoother than on it |
| Where the display ranges sit on the screen | Not done yet. The ranges set how much of VRAM shows, not where the picture sits on a TV: a game that moves its picture to centre it shows it in the same place, and a picture narrower than the mode's full line is stretched to fill the frame, not bordered |
| The texture cache and its clear command | Not done yet |
| A bit-exact rasteriser | There can be 1-pixel seams and small differences in edges, texture coordinates and shading |
| Skipping lines while drawing to the display in interlace; alternating 262 and 263 line frames | Not done yet |
| Switching between NTSC and PAL timing | The timing is the console's region. A game setting the other video mode shows the mode in the status register, but keeps the console's timing |

## Full-motion video

Implemented: the whole MDEC decoder, with all its commands, run-length
decoding, the IDCT, the hardware's colour conversion and every output
depth. It decodes a macroblock at a time as input arrives, and holds one
decoded macroblock until it is read, so players that drain it slice by
slice pace against it. A macroblock takes 448 cycles per 8x8 block to
decode, as games that read a picture while the next is decoded over it
expect (Porsche Challenge's menu video tears without it). Tomb Raider's
and Rayman's intro videos play.

Not implemented:

| Gap | Why not |
| --- | --- |
| The input FIFO filling | Not done yet. It takes any amount of input, so channel 0 never waits |

## Sound

Implemented: 24 voices with ADPCM, the hardware's 4-point interpolation
table, loops, ADSR envelopes, volume sweeps (with negative phase), pitch
modulation, noise and reverb, the CD audio input, capture buffers and the
SPU interrupt. Envelopes and sweeps step as the hardware's envelope unit
does, as psx-spx documents it. Output is 44.1 kHz.

Not implemented:

| Gap | Why not |
| --- | --- |
| The SPU interrupt on key-on at its address, and on reverb or DMA reads | Not done yet. Games that pace streamed audio by it may glitch |
| Reverb's resampling filter | Not done yet. Its tail sounds slightly different |
| Key on and off timing; reading back the hardware's state | Key on and off take effect at once, and some registers read back what was written |

## CD-ROM drive

Implemented: most commands, including reading at single and double speed,
seeking, `GetID`, the table of contents, CD audio playback with its
reports (absolute and track time in turn, with the peak level), and
XA-ADPCM audio with its file and channel filter.

Not implemented:

| Gap | Why not |
| --- | --- |
| `Sync`, `SetClock`, `GetClock`, `GetQ`, `VideoCD` | Not done yet. They return a drive error. Fast-forward, rewind and multisession do nothing |
| Exact drive timing | A fixed acknowledgement delay and a simple seek time. Games sensitive to drive timing may desync streaming or loading |
| XA audio's resampling filter, and a deeper drive audio buffer | XA audio is resampled linearly, and at most a quarter second of drive audio is held, so audio can drop out if the drive gets ahead |

## DMA, timers and interrupts

Implemented: DMA channels 0–4 and 6, in block and linked-list modes. All
three timers, with every clock source, their targets and interrupts, and
timers 0 and 1's sync modes with the hblank and vblank. Every interrupt
source games use is raised.

Not implemented:

| Gap | Why not |
| --- | --- |
| DMA chopping, priorities and waiting for the device | Not done yet, except that the MDEC's channels wait for it and move a block at a time. Every other transfer completes at once |
| The hblank's exact position | Timer 0's hblank is fixed to outside the line's active part (clocks 488 to 3288, or 3300 on PAL), not where the display range puts it |
| Timer 0 counting dot clocks across a resolution change | Not done yet. It jumps |

## Controllers and memory cards

Implemented: a DualShock (SCPH-1200) in each port and a 128 KiB memory
card in each slot, which start formatted. The DualShock starts in digital
mode; its Analog button or the game switches it to analog mode, and the
game can lock the mode. Its config mode answers every query, and maps its
two motors to the bytes each read sends; before that the small motor works
the older way. /ACK is a short pulse after each byte, as on hardware: the
kernel's controller code waits for it to end.

Not implemented:

| Gap | Why not |
| --- | --- |
| A plain digital pad, or an empty card slot | Not done yet. Every card slot has a card, so a game asking which card to save to always finds two. A port can be left empty through the module interface, though the test host has no control for it |
| The DualShock's watchdog, and the 5Ah byte changing after the Analog button | Not done yet. A pad left unread doesn't reset |
| Mouse, GunCon, NeGcon, wheels, multitap, link cable | Not done yet |

## Compiled code

Almost all of a game's code runs from RAM. The build boots the console on
the interpreter until ten seconds after the game starts (long enough for it
to set up its interrupt handlers and its hooks in the kernel),
snapshotting RAM whenever code runs whose bytes have changed;
modules keep the pages of RAM their missed code ran from, which serve as
snapshots too. Every function in the kernel's A, B and C tables is
compiled, as games call them through the tables. It finds the code in each snapshot and compiles it
a 4 KiB page at a time, one version per set of bytes, so overlays get a
version each. Before a page's code runs, the module checks that RAM holds
what it was compiled from. The BIOS is compiled as ROM. Anything the build
missed runs on the interpreter: slower, never wrong.

Not compiled, so run on the interpreter:

- Code no snapshot saw, especially overlays and video players before a
  module has kept their pages.
- Code reached only through jumps the build couldn't resolve.
- Code in the scratchpad, or run through a different address mirror than
  the build saw.
- Code that rewrites itself: a module keeps at most 32 copies of a page.

Limits: 48 snapshots of booting (code after that is checked against the
last one, and usually interpreted), 3000 frames of boot (600 after the
game starts), and fewer than
65,534 page versions.

## Testing

`scripts/fetch-test-roms.sh` fetches JaCzekanski's ps1-tests, which run on
a BIOS from `HOIST_PS1_BIOS`. Tests that print a pass or fail for each case
are checked against the log of a real console that comes with them, with
the cases known to fail listed: GTE commands (all 1150 pass), the mask bit,
DMA priorities and the ordering table clear, the GPU's texture page
register, coprocessor access, code in I/O regions and SPU transfers. The
known failures are the coprocessor-unusable exception, DMA timing, and
code run from I/O regions. Nine drawing tests (triangles, quads,
rectangles, clipping, texture overflow, UV interpolation, VRAM copies,
texture flipping and semi-transparency) are compared with the console's
VRAM, and match it pixel for pixel. Not run: the line and CLUT cache
drawing tests (within a few hundred pixels: the rasteriser and the texture
cache), MDEC output (a quarter of 15-bit values one step off, where the
hardware's IDCT rounding is unknown), the timer and drive tests (timing
that varies, or a modified console or a particular disc), and the pad and
benchmark tests.

Unit tests cover the R3000 instructions, including delay slots, unaligned
access and exceptions, plus some for the GTE, GPU, disc and cue sheets,
drive, timers and their sync modes, controllers, SPU and MDEC.

Not tested: the memory map, interrupt entry, the compiled-code dispatcher
and the build. Compiled code is compared with the interpreter per game with
`crates/runtime/module/examples/diff.rs`.
