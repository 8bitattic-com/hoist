---
title: PlayStation
description: PlayStation support, and its gaps.
sidebar:
  order: 4
---

NTSC only, with discs as bin/cue. PAL discs are refused, and only NTSC
timing exists.

The module runs on the console's own BIOS, which it embeds. The disc stays
outside the module: the host supplies its sectors as the game reads them,
16 at a time, and the module keeps the last 1024. See
[Building a game](../guides/building.md#playstation).

## Games

| Game | State |
| --- | --- |
| Crash Bandicoot | Boots to its title screen and intro; compiled code matches the interpreter frame for frame |
| Spyro the Dragon | Boots to its title screen and intro |
| Rayman | Boots to its title screen and intro |
| Tomb Raider | Stops at its full-motion video |
| Crash Team Racing | Stops at its full-motion video |

Only Crash Bandicoot is in the library, with recordings.

## Discs

Cue sheets with raw 2352-byte tracks (`MODE1/2352`, `MODE2/2352`, `AUDIO`).

Gaps:

- **Cue sheets with `PREGAP` or `POSTGAP` lines are refused**, and only
  `INDEX 01` is read, so times inside a track's gap are wrong.
- **One disc, fixed at boot**: no disc swap or open lid, so multi-disc games
  can't go past disc 1.
- **Japanese discs need a Japanese BIOS.** The drive reports the disc's
  region from its licence text, so a US BIOS such as SCPH-1001 refuses them.
  Untested.
- **No sub-channel data**, so no LibCrypt (a PAL concern, out of scope).
- While the host reads sectors, a frame pauses part way. Emulated timing is
  unaffected, but play can stutter.

## CPU

Every R3000A instruction games use, including the unaligned loads and
stores, with the branch delay slot. Interrupt, syscall and break exceptions
work, and so does the 1 KiB scratchpad. Instructions cost one cycle, with
extra for multiply, divide, and loads by region. Code in RAM that changes
is caught word by word, so compiled code never runs stale.

Gaps:

- **Load delay slots aren't modelled**: an instruction right after a load
  sees the new value, not the old one. Rare in compiled C; hand-written
  assembly may break.
- **Illegal instructions stop the game with an error**, instead of raising
  the reserved instruction exception. So do `SYSCALL`, `BREAK` and illegal
  words in a delay slot, and a jump in a delay slot is ignored.
- **No overflow trap** on `ADD`, `ADDI` and `SUB`, and **no address errors**:
  unaligned accesses are silently aligned.
- **No instruction cache**: code always runs as if cached, so CPU-bound
  scenes may run faster than on hardware.
- **Multiply and divide stall up front** for their full time, and memory
  wait states are fixed, whatever the memory control registers say.
- The COP0 breakpoint registers do nothing, and the coprocessor-usable bits
  are ignored.

## GTE

All 22 documented commands, with the overflow and saturation flags, the
hardware's divide with its table, and its known quirks.

Gaps: each command stalls the CPU for a fixed time at once, where hardware
lets the CPU run on until it reads a result, so GTE-heavy scenes cost a
little more CPU time. Undocumented command numbers do nothing.

## GPU

A software rasteriser at native resolution. Supported: flat, Gouraud,
textured and semi-transparent triangles, quads, lines and rectangles; 4-,
8- and 15-bit textures with the texture window; all four semi-transparency
modes; dithering; the mask bit; the drawing area and offset; VRAM fills,
copies, uploads and downloads. The display has every width, 480i, and
24-bit colour.

Gaps:

- **Drawing and DMA are instant**, and the GPU always reports ready, so
  scenes that would overload the hardware run smoother than on it.
- **The horizontal display range is ignored**: the width comes only from the
  mode, so games with unusual screen widths or centring show extra columns
  or the wrong framing. The vertical range sets the height, not the
  position.
- **Rectangle texture flipping isn't implemented**, so flipped sprites show
  unflipped.
- **No texture cache**, and its clear command is ignored.
- **The rasteriser isn't bit-exact**: there can be 1-pixel seams and small
  differences in edges, texture coordinates and shading.
- Not modelled: skipping lines while drawing to the display in interlace,
  and the alternating 262 and 263 line frames of interlace.

## Full-motion video

The MDEC decoder is complete: all its commands, run-length decoding, the
IDCT, and every output depth. Full-motion video still doesn't play, and the
cause isn't confirmed. The likely ones:

- **The MDEC decodes only once a command's whole input has arrived**, where
  hardware decodes block by block as input streams in. A player that feeds
  input in pieces, or slightly short, never gets output, and the MDEC stays
  busy.
- **DMA doesn't wait for the device**: a transfer runs to completion the
  moment it starts, so reading the MDEC's output before it exists gets zeros.

## Sound

24 voices with ADPCM, loops, ADSR envelopes, pitch modulation, noise and
reverb, the CD audio input, capture buffers and the SPU interrupt. Output is
44.1 kHz.

Gaps:

- **Linear interpolation** instead of the hardware's Gaussian filter, so the
  sound is brighter and slightly aliased.
- **Volume sweeps are missing**: a sweeping volume jumps to full volume, so
  fades come out as sudden loud sounds.
- **The SPU interrupt fires only in some cases**: not on key-on at its
  address, nor on reverb or DMA reads. Games that pace streamed audio by it
  may glitch.
- **Reverb has no resampling filter**, so its tail sounds slightly different.
- Key on and off take effect at once, and some registers read back what was
  written rather than the hardware's state.

## CD-ROM drive

Most commands are supported, including reading at single and double speed,
seeking, `GetID`, the table of contents, CD audio playback with its reports,
and XA-ADPCM audio with its file and channel filter.

Gaps:

- **Missing commands return a drive error**: `Sync`, `SetClock`, `GetClock`,
  `GetQ` and `VideoCD`. Fast-forward, rewind and multisession do nothing.
- **CD audio position reports are wrong** (absolute time flagged as
  relative), so games showing track time show it wrong.
- **Drive timing is approximate**: a fixed acknowledgement delay and a simple
  seek time. Games sensitive to drive timing may desync streaming or
  loading.
- **XA audio is resampled linearly**, and at most a quarter second of drive
  audio is held, so audio can drop out if the drive gets ahead.

## DMA, timers and interrupts

DMA channels 0–4 and 6 run, in block and linked-list modes. All three timers
run, with every clock source, their targets and interrupts. Every interrupt
source games use is raised.

Gaps:

- **Every DMA transfer completes at once**, with no chopping, priorities or
  waiting for the device. This is a likely cause of the full-motion video
  problem.
- **Timers 0 and 1 ignore their sync modes** (pausing or resetting in
  H-blank or V-blank), so raster timing and V-blank measurement get wrong
  counts.
- Changing the horizontal resolution while timer 0 counts dot clocks makes
  it jump.

## Controllers and memory cards

One digital controller in port 1 and one 128 KiB memory card in slot 1,
which starts formatted.

Gaps:

- **Port 2 is empty**: no second player and no second memory card.
- **No analog controller or DualShock**, and no vibration. Analog-only games
  such as Ape Escape find no compatible controller.
- **No other peripherals**: mouse, GunCon, NeGcon, wheels, multitap or the
  link cable.

## Compiled code

Almost all of a game's code runs from RAM. The build boots the console on
the interpreter, and replays recordings, snapshotting RAM whenever code runs
whose bytes have changed. It finds the code in each snapshot and compiles it
a 4 KiB page at a time, one version per set of bytes, so overlays get a
version each. Before a page's code runs, the module checks that RAM holds
what it was compiled from. The BIOS is compiled as ROM.

Runs on the interpreter instead:

- **Code no snapshot saw**, especially overlays and video players when no
  recording reached them.
- Code reached only through jumps the build couldn't resolve.
- Instructions whose delay slot crosses into the next 4 KiB page.
- Code in the scratchpad, or run through a different address mirror than
  the build saw.

Limits: 48 snapshots per recording (code after that is checked against the
last one, and usually interpreted), 3000 frames of boot, and fewer than
65,534 page versions.

## Testing

- Unit tests cover the R3000 instructions, including delay slots, unaligned
  access and exceptions, plus a few for the GTE, GPU, disc, timers,
  controllers and SPU.
- No tests for the CD-ROM drive, MDEC, DMA, the memory map, interrupt entry,
  the compiled-code dispatcher or the build. No PlayStation test programs are
  fetched.
- Compiled code is compared with the interpreter by hand, per game, with
  `crates/runtime/module/examples/diff.rs`.
