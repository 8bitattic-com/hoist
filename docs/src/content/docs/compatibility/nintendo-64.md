---
title: Nintendo 64
description: Nintendo 64 support, and its gaps.
sidebar:
  order: 5
---

NTSC and PAL, by the cart's region, with every game given the Expansion
Pak's 8 MiB. ROMs in any byte order (`.z64`, `.v64`, `.n64`) build into a
module holding the console's own order. Super Mario 64, Ocarina of Time,
GoldenEye and Banjo-Kazooie start and run.

A game is slow until its code has been
[learned from play](../guides/playing.md#misses): on one thread of a desktop PC
(Core i7-9700K), Super Mario 64's opening goes from about 9 frames a second to
110, and Ocarina of Time's title from 16 to 155. The scenes after Ocarina of
Time's title average about 145.

Each section below lists what is implemented, then what isn't and why.

## Boot

Implemented: the state the PIF and the cart's boot code leave, without
running either: the game's first MiB at its entry point (lower for the
6103 and 6106), the end of the boot code at the bottom of RDRAM, where it
runs from (Banjo-Kazooie looks for it), the variables libultra reads from low
RDRAM, what the boot code fills DMEM and IMEM with, and coprocessor 0 and the
PI as a console has them after booting. The boot chip is the one whose seed
reproduces the header's check, or a 6102 if none does, and the PIF answers the
6105's challenge.

Not implemented:

| Gap | Why not |
| --- | --- |
| Running the boot code (IPL3) itself | Not done yet, and the 6106's, which is encrypted, isn't left in RDRAM. A game that checks what the boot code left beyond the above may behave differently |
| The 64DD | Not done yet |

## CPU

Implemented: every VR4300 instruction games use, with 64-bit registers and
32-bit instructions sign-extending their results, branch-likely, the
unaligned loads and stores, LL/SC, traps, SYSCALL, BREAK and ERET. The FPU
works in both register modes, with conversions in every rounding mode and
the compares. Coprocessor 0 has the timer and its interrupt, the TLB, and
exceptions, among them coprocessor unusable: libultra waits for a thread's
first FPU instruction to raise it before it saves that thread's FPU
registers when switching threads. Code at an address the TLB doesn't map
raises a TLB miss, which GoldenEye answers by loading the page of code
from the cart. Every test in PeterLemon's CPU, FPU and COP0 suites shows what
a console does, and 6 of the 17 in its exceptions suite; the rest need the
exceptions below.

Not implemented:

| Gap | Why not |
| --- | --- |
| TLB misses on loads and stores, address error and overflow exceptions | Compiled code can't fault on a load or store yet. An unmapped load reads 0, and an unmapped store does nothing. A store to a page mapped read-only goes through. An unaligned access uses the address rounded down, and an add that overflows wraps |
| SYSCALL, BREAK and traps in a delay slot, and the reserved instruction exception | Not done yet. One there, or an instruction the CPU doesn't have, stops the game |
| The FPU's exceptions and rounding modes in arithmetic | Arithmetic rounds to nearest, and denormal results are kept, not flushed to 0. Results that are NaN are the VR4300's quiet NaN |
| Caches and memory timing | Every instruction costs a cycle, plus multiply, divide and FPU latencies. DMA from the cart takes the time its registers set |

## RSP

Implemented: the scalar core and the whole vector unit, with the
accumulator, flags, the divide unit and its tables, and every load and
store. It runs beside the CPU at the RCP's clock, its microcode compiled
once play has found it (see [Compiled code](#compiled-code)) and on the
interpreter until then. 47 of PeterLemon's 56 RSP tests show what a
console does.

Not implemented:

| Gap | Why not |
| --- | --- |
| Some reserved vector opcodes, LWV, LFV from an element other than 0, and VMULQ's rounding | Graphics and sound microcode don't use them (VMULQ is for MPEG) |
| Instruction and DMA timing | Every instruction costs a cycle, and SP DMA is instant |

## RDP

Implemented: a software rasteriser. Fill and copy modes, one and two
cycles, rectangles and every triangle type, TMEM with its loads, every
texture format but YUV, palettes, the tiles' clamp, mirror, mask and
shift, the three-point filter, mipmap levels with sharpened and detail
textures, the colour combiner, alpha compare against a value or noise, the
blender, and the compressed depth buffer.

Triangles are drawn in the RDP's own fixed point. The edge walker steps each
edge a quarter line at a time, and each pixel's coverage of its eight samples
decides whether it is drawn. Alpha can scale the coverage, which is how games
cut the clear parts out of a texture, and the coverage can stand in for the
alpha. Attributes step by addition as the RDP's do. Perspective divides through
the RDP's reciprocal table, and the level of detail is worked out as the RDP
works it out. A partly covered pixel takes its shade and depth at a sample it
covers, so they aren't extrapolated past the triangle. The combiner works in 9
bits and clamps only its end result, so the first of two cycles can leave the
range a colour has. The blender weighs by the top five bits of its alphas, as
the RDP's does.

The framebuffer holds each pixel's coverage too, partly in RDRAM's hidden bits,
which only the RDP reads. See-through surfaces use it to tint the pixels along an
edge that two triangles share once, not twice.

90 of PeterLemon's 127 RDP tests match their screenshots. 30 more differ in
under 6% of their pixels, at edges and in how textures filter. The rest use YUV
textures or the chroma key, except one, whose screenshot is stretched: the
colours it draws to an 8-bit framebuffer match, but not where their edges are.

An 8-bit framebuffer takes a pixel's red at an even address and its green at an
odd one. Copy mode moves eight bytes at a time, which are side by side in the
texture, and steps once for them.

How a primitive's pixels go through the pipeline (the texture format and
filter, the combiner's inputs, the blender) is worked out once for the
primitive, not for each pixel, and a palette is decoded once each time it is
loaded. A combiner or blender cycle that passes its input on unchanged is
skipped. The pixels then go through eight at a time. The depth test comes first,
so where all eight are hidden their texels and colours aren't worked out.

The RDP draws on all the module's threads. Commands are queued, and
drawn at a full sync, when a field is shown, or before a command that
would touch the queue's memory out of order: a texture load from what it
draws to, or a draw over a texture it loads or over its lines at another
offset. Each thread then runs the whole queue on its own copy of the
RDP's state and draws every nth line, so the picture is the same on any
number of threads. It skips a triangle's other lines, rather than walk them.

Not implemented:

| Gap | Why not |
| --- | --- |
| Rectangles on the edge walker | Not done yet. A rectangle covers whole pixels and takes its texture from its corner, so a filtered texture can sit a pixel apart at its edges |
| Anti-aliased edges and dither | An opaque surface's edges aren't blended with what is behind them, and count as whole pixels, and there is no dither |
| Hidden bits when the CPU writes to RDRAM | They keep what the RDP last wrote. Only a see-through edge drawn over such pixels could tell |
| YUV textures, and noise and the chroma key in the combiner | Not done yet. The combiner reads noise and the key as 0 |
| Drawing taking time | The RDP reports a list done as soon as the game sends it, or ends a freeze |

## Video

Implemented: the VI's timing and interrupt, and its picture: the
framebuffer's pixels the video ranges cover, in 16 or 32 bits.

Where the host draws with WebGPU or WebGL2 (level 1, see the
[module interface](../reference/module-interface.md#drawing-on-the-gpu)), the
VI runs on the GPU: the module hands over the framebuffer's pixels the picture
shows, and a fragment shader (`vi.wgsl`) turns them into the picture. It makes
the picture itself as well only when the host asks, as the player's `?check`
mode does to compare the two; they are the same on WebGPU and WebGL2, pixel for
pixel. The RDP stays in software: games read what it draws, and waiting for the
GPU to hand it back would cost about as much time as it saves.

Not implemented:

| Gap | Why not |
| --- | --- |
| The VI's filters (anti-aliasing, divot, dither filter) and gamma | Not done yet |
| Interlaced fields woven into one picture | Not done yet. Each field is shown as a picture of its own, and odd fields aren't moved down half a line. Where a game gives each field every other line, a 640 by 480 picture shows as 640 by 240 |
| Where the picture is on the screen | Not done yet. The picture is only the pixels shown, without the border around them, and its size follows the video ranges |

## Sound

Implemented: the AI's two buffers, played at the rate the game sets and
resampled to 48 kHz.

Not implemented:

| Gap | Why not |
| --- | --- |
| A filter on the resampling | Not done yet. Each sample is held until the next, so high tones alias a little |

## Controllers and saves

Implemented: a standard controller in each of the four ports, over the
joybus, each with a Controller Pak of 32 KiB, and the cart's save memory:

- EEPROM of 512 bytes or 2 KiB, on the joybus
- SRAM of 32 KiB, or in banks (Dezaemon 3D has three)
- FlashRAM of 128 KiB, as a Macronix MX29L1100 or MX29L1101

EEPROM and FlashRAM are busy for a console's time while they write. An image
doesn't say what its game saves in, so hoist has a list of games by their
code. Homebrew says in its header, as the EverDrive and libdragon have it.
`hoist info` shows which a game has.

The Controller Paks start formatted and empty, and are each a save of their own.
They belong to one game: another game's notes aren't on them. Most games that use
one show a menu of what is on it if Start is held as they begin.

Not implemented:

| Gap | Why not |
| --- | --- |
| Rumble Pak, Transfer Pak | Not done yet. A controller holds one pak at a time, so each would take the Controller Pak's place |
| The mouse, and the Voice Recognition Unit (Hey You, Pikachu!) | Not done yet. Every port has a standard controller |
| The clock in Animal Forest's cart | Not done yet |
| The first read of a Macronix chip's status giving half of what was read before | No game is known to need it |

## Compiled code

Games run their code from RDRAM, where they copy it from the cart. Modules
keep the 4 KiB pages of RDRAM their interpreter ran code from, and report
them with their misses. The build finds the code in each page and compiles
it; it never runs the game, so a new game's first module runs wholly on the
interpreter. Before compiled code runs, the module checks that RDRAM holds
what it was compiled from, and trusts that until a store or a DMA writes
one of those words. An idle loop (a branch to itself) skips the clock to
the hardware's next event, in compiled code and the interpreter alike.
Anything the build missed runs on the interpreter: slower, never wrong.
Super Mario 64 and Ocarina of Time match the interpreter frame for frame,
compiled.

Code the TLB maps is compiled the same way, as pages at the addresses the
CPU runs them at. The module looks up where in RDRAM a page is when it
runs, so a game can load it anywhere (GoldenEye keeps most of its code on
the cart and loads pages of it as they are needed). A branch whose delay
slot is on the next page runs on the interpreter.

All other code is compiled to run wherever it is loaded. Games that load
code wherever there is room relocate it there, as a linker would: jumps
within it and addresses of its own code and data move with it (Ocarina of
Time loads each actor's code this way). The build splits such code into
blocks and works out from the code alone which words would move: jumps, and
addresses built with `LUI` and an immediate, that land near the block. When
the module meets code it has no page for, it looks the words there up in an
index of the blocks, ignoring the fields that move, then checks every word
of the block against memory as it would be moved that far. A block runs
only where memory holds exactly its words, moved; a wrong guess only leaves
code on the interpreter. Code run from both cached and uncached addresses is
compiled for each, as its jumps to code elsewhere differ.

The RSP's microcode is compiled the same way, with IMEM as one page. Modules
keep a copy of IMEM for each set of microcode their interpreter ran (a graphics
task's, an audio task's, each overlay), the build compiles each, and a module
checks IMEM against them when something has written it since. Compiled
microcode goes back to the dispatcher after each write to the SP's or DP's
registers, which can halt the RSP or load new microcode.

Not compiled until play finds it, so run on the interpreter at first:

- All of a new game's code.
- Code only reached from another page, unless a label names it.

Never compiled:

- Code run from the cart.
- The instructions that change in code that rewrites itself: a module keeps at
  most 32 copies of a page, and at most 32 of IMEM, and where more than 8
  versions of such code were on a page, the build compiles only the
  instructions they agree on.

Once a game is learned, the RDP, drawing in software, is the largest part of a
frame's time: about 30%, on one thread, in Ocarina of Time's opening. The CPU's
compiled code takes about as long.

## Testing

`scripts/fetch-test-roms.sh n64` fetches PeterLemon's tests, and
`cargo test --release -p 'hoist-n64*'` runs them. Each draws its results, and is
compared with its screenshot: tests that print a pass or fail per case by how
much pass and fail they show, pictures by how many pixels differ (a match is
under 1% of them). The ones that differ are listed with the reason and by how
much, and a test fails if that changes: record the new amount when it is closer.
A test that moves its picture is compared at the closest of its frames. Three
come without a screenshot, so aren't run: `COP0Register`, `CP1TIMINGNTSC` and
`CPUTIMINGNTSC`.

Unit tests cover the save memories, the Controller Paks, the joybus, the TLB,
the FPU and the VI, among others.

Compiled code is compared with the interpreter on some of PeterLemon's tests and
on made up games: random FPU instructions, an RSP that reads what the CPU keeps
writing, code the TLB maps, code that moves, and saves of each kind: see
[Testing](../guides/tests.md#comparing-compiled-code-with-the-interpreter).
