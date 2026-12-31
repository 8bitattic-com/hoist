---
title: PlayStation
description: PlayStation support, and its gaps.
sidebar:
  order: 4
---

NTSC and PAL, with discs as bin/cue, and games on several discs. The
console is the disc's region (the first disc's, for a game on several): a
European disc runs on a PAL console, at 50 frames a second.

The module runs on the console's own BIOS, which it embeds. The disc stays
outside the module: the host supplies its sectors as the game reads them, 16 at
a time, and the module keeps the last 1024. See
[Building a game](../guides/building.md#playstation).

Each section below lists what is implemented, then what isn't and why.

## Discs

Implemented: cue sheets with raw 2352-byte tracks (`MODE1/2352`,
`MODE2/2352`, `AUDIO`), with pregaps held in the track's file (`INDEX 00`)
or added by `PREGAP` and `POSTGAP` lines. Added gaps read as silence.
The drive reports a position in a pregap as the next track's index 0, as
the subchannel does: Tomb Raider seeks into one to start its music.

Builds [pack](../guides/building.md#packed-discs) the discs, to load them a piece at
a time over a network. The module says where the drive is heading as it seeks,
and [recordings of play](../guides/playing.md#disc-reads) say what a game reads
next, so a host can load ahead.

A game on several discs is one module, which starts with the first disc
in. Changing discs opens the lid for 2.5 seconds, then closes it on the
next disc, which spins up for a second, as DuckStation does: Metal Gear
Solid checks for its next disc only once the lid has been open a while.
Opening the lid stops the drive with an error, the status shows it open
until the game asks with it closed, and commands that need a disc fail
while it is open. The lid can also be left open.

European games with LibCrypt copy protection keep a key in sectors whose
subchannel position fails its checksum. The drive ignores those and goes on
reporting the last good position, as a console's does. Which sectors they are
comes from the disc's `.sbi` file: see
[Copy-protected games](../guides/building.md#copy-protected-games). Spyro:
Year of the Dragon reads its key right.

The build refuses a disc whose tracks aren't raw 2352-byte sectors, whose
first track isn't data, or whose cue sheet gives a track no `INDEX 01` or a
place past the end of its file. It also refuses a disc known to have LibCrypt
without its `.sbi` file, and an `.sbi` that is damaged or names sectors the disc
doesn't have.

Not implemented:

| Gap | Why not |
| --- | --- |
| Indexes after `INDEX 01` | Not done yet. The subchannel reports index 1 to the end of the track |
| A `PREGAP` on the first track other than the 2-second lead-in | It would move the file system: the cue sheet is refused |
| Japanese discs on a US BIOS | The drive reports the disc's region from its licence text, so a US BIOS such as SCPH-1001 refuses them. A Japanese BIOS should work; untested |
| Reading sectors without pausing | While the host reads sectors it hasn't loaded ahead, a frame pauses part way. Emulated timing is unaffected, but play can stutter |

## CPU

Implemented: every R3000A instruction games use, including the unaligned loads
and stores, with the branch delay slot. Interrupt, syscall and break exceptions
work, and so does the 1 KiB scratchpad. Instructions for the missing COP1 and
COP3, loads and stores of COP0, and COP0 and COP2 operations that don't exist
do nothing, as on a console. Instructions cost one cycle, with extra for
multiply, divide, loads by region, and code run from uncached addresses. Code
in RAM that changes is caught word by word, so compiled code never runs stale.

Not implemented:

| Gap | Why not |
| --- | --- |
| Load delay slots | Not done yet. An instruction right after a load sees the new value, not the old one. Rare in compiled C; hand-written assembly may break |
| The reserved instruction exception | Not done yet. Instructions that don't exist stop the game with an error, as do `SYSCALL`, `BREAK` and illegal words in a delay slot; a jump in a delay slot is ignored |
| Overflow traps on `ADD`, `ADDI` and `SUB`; address errors | Not done yet. Unaligned accesses are silently aligned |
| The instruction cache | Not done yet. Code at cached addresses always runs as if in the cache, so CPU-bound scenes may run faster than on hardware |
| Code in the scratchpad or I/O areas | Not done yet. It reads as `nop`s |
| Bus errors | Not done yet. Unmapped reads give all ones |
| Reset | Reset is a power-on with the first disc in: only the memory cards and the controllers plugged in are kept, and the controllers go back to digital mode |
| Multiply and divide stalling only when read; wait states from the memory control registers | Multiply and divide stall up front for their full time, and wait states are fixed |
| COP0 breakpoints and the coprocessor-usable bits | Not done yet. The breakpoint registers keep what is written, but nothing stops on them. A coprocessor works with its bit clear, with no coprocessor-unusable exception; games keep the ones they use on |

## GTE

Implemented: all 22 documented commands, with the overflow and saturation
flags, the hardware's divide with its table, and its known quirks.

Not implemented:

| Gap | Why not |
| --- | --- |
| The CPU running on while a command works | Each command stalls the CPU for a fixed time at once, so GTE-heavy scenes cost a little more CPU time |
| Undocumented command numbers | They do nothing |

## GPU

Implemented: a software rasteriser at native resolution, with flat, Gouraud,
textured and semi-transparent triangles, quads, lines and rectangles; 4-, 8-
and 15-bit textures with the texture window; all four semi-transparency modes;
dithering; the mask bit; the drawing area and offset; flipped textured
rectangles (the later GPU's E1 bits 12 and 13, which is the GPU the console
reports); VRAM fills, copies, uploads and downloads. The display has every
width, 480i, and 24-bit colour, and shows as much of each line and as many
lines as the game's display ranges cover. The frame is as tall as what they
covered over the last second or two, so it keeps its size when a game's
pictures differ, as those of the European Spyro: Year of the Dragon do. While
they take turns, lines that only some of them reach keep what they showed. If
all of them are up to 8 lines too many for a television, the frame leaves the
first and last few out.

Not implemented:

| Gap | Why not |
| --- | --- |
| Drawing taking time | It is instant, and the GPU always reports ready, so scenes that would overload the hardware run smoother than on it |
| Where the display ranges sit on the screen | Not done yet. The ranges set how much of VRAM shows, not where the picture sits on a TV: a game that moves its picture to centre it shows it in the same place after a second or two. A picture narrower than the mode's full line has a narrower [shape](../reference/module-interface.md#the-pictures-shape), without borders |
| The texture cache and its clear command | Not done yet |
| Bit-exact lines | Lines can differ slightly in place and shade. Triangles, quads and rectangles match a console in the [tests](#testing) |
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
| Bit-exact pictures | How the hardware's IDCT rounds is unknown. Colours can be a step off: see [Testing](#testing) |

## Sound

Implemented: 24 voices with ADPCM, the hardware's 4-point interpolation table,
loops, ADSR envelopes, volume sweeps (with negative phase), pitch modulation,
noise and reverb, which runs at half the rate behind the hardware's resampling
filter, the CD audio input, capture buffers and the SPU interrupt: for voices,
the reverb, the capture buffers and transfers, with DMA reads running 40h bytes
ahead of their data. Envelopes and sweeps step together, by one counter, and go
through the same levels as a console's. Decoding, interpolation, the reverb and the mix
round as the hardware does, bit for bit. Keys are looked at every other sample,
and a voice's attack starts four samples after its key-on is taken. Voices read
four samples at a time, ahead of what is heard, and read on when they are
silent, so those can interrupt too. Within a sample the voices take their
registers one after the other, and then the reverb does. Switching
the SPU off ends every voice, as on a console, leaves the drive's audio and the
reverb on, and makes its DMA wait. Output is 44.1 kHz.

Transfers to and from sound RAM go through a FIFO of 32 halfwords, 24 of them a
sample, and DMA waits for it, as on a console: an upload of 64 KiB takes about 31
milliseconds. As there, what is written by hand waits for a write to SPUCNT, and
leaving the transfer mode as soon as the DMA is over loses the upload's end.

Switching the reverb off stops it writing its buffer, and it plays what is there
on. Some games do so while the end of the BIOS's sound is in it, which then
repeats quietly until they set the sound chip up. Consoles do this too; how loud
it is depends on how soon the game loads.

Not implemented:

| Gap | Why not |
| --- | --- |
| The unused registers at 1F801E60h to 1F801E7Fh | They read as 0. A console's keep what is written, and do nothing else |

## CD-ROM drive

Implemented: most commands, including reading at single and double speed,
seeking, `GetID`, the table of contents, CD audio playback with its
reports (absolute and track time in turn, with the peak level), and
XA-ADPCM audio with its file and channel filter. The disc stops when a read
or playback runs off its end, and takes a second to spin up again. `Pause` is
refused with an error until the head has found the first sector of a read or
playback, as on a console. `GetlocL` fails until the head has found a data
sector where it was last sent, and while audio plays, so a game can ask it
whether a seek is over. The drive says it is an early console's (version C0),
which has no `GetQ` or `VideoCD`: they return an error, as there. A game that
asks the drive whether the console has a modchip is told it hasn't.

Not implemented:

| Gap | Why not |
| --- | --- |
| `Forward`, `Backward`, `SetSession` and `Reset` | Not done yet. The drive accepts them and does nothing |
| Exact drive timing | Pauses, stops, changes of speed and spinning up take the times measured on consoles, but a command's acknowledgement is a fixed delay, the short one before an interrupt that waited for the last is DuckStation's, and seeks are fitted to the few times measured. Games sensitive to drive timing may desync streaming or loading |
| Muting XA audio alone (`ADPMUTE`) | Not done yet. `Mute` works, for all the drive's audio |
| `Play` after an automatic pause at a track's end | It goes on to the next track. A console's stays at the end of the old one, and pauses again at once |
| XA audio's resampling filter, and a deeper drive audio buffer | XA audio is resampled linearly, and at most a quarter second of drive audio is held, so audio can drop out if the drive gets ahead |

## DMA, timers and interrupts

Implemented: DMA channels 0–4 and 6, in block and linked-list modes. All
three timers, with every clock source, their targets and interrupts, and
timers 0 and 1's sync modes with the hblank and vblank. On the system clock
a target of T repeats every T + 2 cycles, as on a console. Every interrupt
source games use is raised.

Not implemented:

| Gap | Why not |
| --- | --- |
| DMA chopping, priorities and waiting for the device | Not done yet, except that the MDEC's and the SPU's channels wait for it and move a block at a time. Every other transfer completes at once, stalling the CPU for a cycle a word |
| An interrupt for each block of a transfer (`DICR`'s bits 0 to 6) | Not done yet. A channel interrupts only at the end of its transfer |
| Linked lists that loop | Not done yet. The transfer ends after about a million packets. A console's goes on until the game stops it |
| The hblank's exact position | Timer 0's hblank is fixed to outside the line's active part (clocks 488 to 3288, or 3300 on PAL), not where the display range puts it |
| Timer 0 counting dot clocks across a resolution change | Not done yet. It jumps |

## Controllers and memory cards

Implemented: a DualShock (SCPH-1200) in each port and a 128 KiB memory
card in each slot, which start formatted. In the module interface, the second
port's is controller 4. The DualShock starts in digital
mode; its Analog button or the game switches it to analog mode, and the
game can lock the mode. Its config mode answers every query, and maps its
two motors to the bytes each read sends; before that the small motor works
the older way. /ACK is a short pulse after each byte, as on hardware: the
kernel's controller code waits for it to end.

A Multitap can take the DualShock's place in either port or both, with four
DualShocks, which games read one at a time or all together. In the second port
they are controllers 4 to 7. Crash Team Racing lets four players in with one, and
Micro Machines V3 eight with two.

Not implemented:

| Gap | Why not |
| --- | --- |
| A plain digital pad, or an empty card slot | Not done yet. Every card slot has a card, so a game asking which card to save to always finds two. A port can be left empty through the module interface, though the test host has no control for it |
| Memory cards in a Multitap's slots B to D | Not done yet. They are empty, and the port's own card is in slot A |
| The DualShock's watchdog, and the 5Ah byte changing after the Analog button | Not done yet. A pad left unread doesn't reset |
| Mouse, GunCon, NeGcon, wheels, link cable | Not done yet |

## Compiled code

Almost all of a game's code runs from RAM. The build reads the game's boot
program from the disc, and takes the pages of RAM modules kept, which their
missed code ran from (the BIOS's kernel and the game's overlays); it never
runs the game. It finds the code in each and compiles it a 4 KiB page at a
time, one version per set of bytes, so overlays get a version each. Before
a page's code runs, the module checks that RAM holds what it was compiled
from. The BIOS is compiled as ROM. Anything the build missed runs on the
interpreter: slower, never wrong.

Not compiled until play finds it, so run on the interpreter at first:

- The kernel, overlays and video players: code not in the boot program.
- Code reached only through jumps the build couldn't resolve.
- Code run through a different address mirror than the build saw.

Never compiled:

- The instructions that change in code that rewrites itself: where more than 8
  versions of such code were on a page, the build compiles only the
  instructions they agree on.
- Some code on pages whose parts a game replaces in turn, as they hold too many
  mixtures: a module keeps at most 32 copies of a page, and 1024 pages in all.

## Testing

`scripts/fetch-test-roms.sh ps1` fetches JaCzekanski's ps1-tests and
[nugget's sound tests](https://github.com/pcsx-redux/nugget/tree/main/tests/spu), and
`cargo test --release -p hoist-ps1` runs them on
[OpenBIOS](https://github.com/pcsx-redux/nugget/tree/main/openbios), a free
BIOS. Tests that print a pass or fail for each case are checked against the log
of a real console that comes with them, with the cases known to fail listed:
GTE commands (all 1150 pass), the mask bit, DMA priorities and the ordering
table clear, the GPU's texture page register, coprocessor access, code in I/O
regions and SPU transfers. The known failures are the coprocessor-unusable
exception, and code run from the scratchpad and
I/O regions. Nine drawing tests (triangles, quads, rectangles, clipping,
texture overflow, UV interpolation, VRAM copies, texture flipping and
semi-transparency) are compared with the console's VRAM, and match it pixel for
pixel. Not run: the line and CLUT cache drawing tests (each a little under a
thousand pixels off: the line drawing and the texture cache), MDEC output (a
quarter of 15-bit values one step off, where the hardware's IDCT rounding is
unknown), the timer and drive tests (timing that varies, or a modified console
or a particular disc), and those of the pad, benchmarks, memory access time and
width, DMA chopping and looping lists, and the GPU's bandwidth and version.

nugget's sound tests hold what its author measured on consoles. All 32 run pass:
decoding, envelopes, sweeps, keys, interrupts, capture buffers, the reverb,
register writes within a sample and transfers.
Not run: the longest (`spu`, a minute and a half, whose 53 cases pass too), and those
that need a console's recording to compare with.

Unit tests cover the R3000 instructions, including delay slots, unaligned access
and exceptions, plus some for the memory map, DMA, GTE, GPU, drive, timers and
their sync modes, controllers, the Multitap, memory cards, SPU and MDEC. In the
build they cover cue sheets, playlists, the disc's file system, `.sbi` files,
and how pages of RAM are split into versions.

Compiled code is compared with the interpreter on OpenBIOS and on two made up
games, one of random instructions, some of which rewrite the code that runs, and
one that talks to the controllers and memory cards: see
[Testing](../guides/tests.md#comparing-compiled-code-with-the-interpreter).
