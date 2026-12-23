---
title: Nintendo 64
description: Nintendo 64 support, and its gaps.
sidebar:
  order: 5
---

NTSC and PAL, by the cart's region, with every game given the Expansion
Pak's 8 MiB. ROMs in any byte order (`.z64`, `.v64`, `.n64`) build into a
module holding the console's own order. Super Mario 64 and Ocarina of Time
reach their title screens; Ocarina of Time's intro runs at about 105
frames a second in a module, and its attract mode at about 85.

Each section below lists what is implemented, then what isn't and why.

## Boot

Implemented: the state the PIF and the cart's boot code leave, without
running either: the game's first MiB at its entry point (lower for the
6103 and 6106), the variables libultra reads from low RDRAM, what the boot
code fills DMEM and IMEM with, and coprocessor 0 and the PI as a console
has them after booting. The boot chip is the one whose seed reproduces
the header's check, and the PIF answers the 6105's challenge.

Not implemented:

| Gap | Why not |
| --- | --- |
| Running the boot code (IPL3) itself | Not done yet. A game that checks what the boot code left beyond the above may behave differently |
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
a console does.

Not implemented:

| Gap | Why not |
| --- | --- |
| TLB misses on loads and stores, address error and overflow exceptions | Compiled code can't fault on a load or store yet. An unmapped load reads 0, and an unmapped store does nothing |
| Exceptions in a delay slot | Not done yet. A SYSCALL, BREAK or trap there stops the game |
| The FPU's exceptions and rounding modes in arithmetic | Arithmetic rounds to nearest. Results that are NaN are the VR4300's quiet NaN |
| Caches and memory timing | Every instruction costs a cycle, plus multiply, divide and FPU latencies |

## RSP

Implemented: the scalar core and the whole vector unit, with the
accumulator, flags, the divide unit and its tables, and every load and
store. It runs beside the CPU at the RCP's clock, its microcode compiled
where a build saw it (see [Compiled code](#compiled-code)) and on the
interpreter otherwise. 45 of PeterLemon's 56 RSP tests show what a
console does.

Not implemented:

| Gap | Why not |
| --- | --- |
| The reserved vector opcodes, LWV, LFV from an element other than 0, and the rounding of VMULQ and VMACQ | Graphics and sound microcode don't use them (VMULQ and VMACQ are for MPEG) |
| SP DMA rows with skips that aren't whole doublewords | Not done yet |

## RDP

Implemented: a software rasteriser. Fill and copy modes, one and two
cycles, rectangles and every triangle type, TMEM with its loads, every
texture format but YUV, palettes, the tiles' clamp, mirror, mask and
shift, the three-point filter, mipmap levels, the colour combiner, alpha
compare, the blender, and the compressed depth buffer.

Triangles are drawn in the RDP's own fixed point. The edge walker steps
each edge a quarter line at a time, and each pixel's coverage of its
eight samples decides whether it is drawn. Alpha can scale the coverage,
which is how games cut the clear parts out of a texture, and the coverage
can stand in for the alpha. Attributes step by addition
as the RDP's do. Perspective divides through the RDP's reciprocal table,
and the level of detail is worked out as the RDP works it out. A partly
covered pixel takes its shade and depth at a sample it covers, so they
aren't extrapolated past the triangle. The blender weighs in eighths as
the RDP's does.

67 of PeterLemon's 126 RDP tests match their screenshots; most of the
rest differ by a few per cent at edges. How a primitive's pixels go
through the pipeline (the texture format and filter, the combiner's
inputs, the blender) is worked out once for the primitive, not for each
pixel, and a palette is decoded once when it is loaded. A combiner or
blender cycle that passes its input on unchanged is skipped. The depth
test comes first, so a hidden pixel's texels and colour aren't worked
out.

The RDP draws on all the module's threads. Commands are queued, and
drawn at a full sync, when a field is shown, or before a command that
would touch the queue's memory out of order: a texture load from what it
draws to, or a draw over a texture it loads or over its lines at another
offset. Each thread then runs the whole queue on its own copy of the
RDP's state and draws every nth line, so the picture is the same on any
number of threads. Ocarina of Time's file
select, the heaviest screen measured, runs at about 54 frames a second
on one thread and 123 on four.

Not implemented:

| Gap | Why not |
| --- | --- |
| Rectangles on the edge walker | Rectangles are still drawn pixel by pixel from their corner, so a filtered texture can sit a pixel apart at their edges |
| Coverage in the framebuffer, anti-aliased edges and dither | Coverage decides which pixels are drawn, but isn't stored or blended into edges, and there is no dither |
| YUV textures | Not done yet |
| Drawing taking time | Commands are drawn as soon as they arrive, or when the game ends a freeze |

## Video

Implemented: the VI's timing and interrupt, and its picture: the
framebuffer's pixels the video ranges cover, in 16 or 32 bits.

Where the host draws with WebGPU or WebGL2 (level 1, see the [module
interface](../reference/module-interface.md#drawing-on-the-gpu)), the VI
runs on the GPU: the module hands over the framebuffer's pixels the
picture shows, and a fragment shader (`vi.wgsl`) turns them into the
picture. It still makes the picture itself as well, so the player's
`?check` mode can compare the two; they are the same on WebGPU and WebGL2,
pixel for pixel. It is the first part of the console on the GPU, and the
groundwork for the RDP there (level 2, with compute shaders).

Not implemented:

| Gap | Why not |
| --- | --- |
| The VI's filters (anti-aliasing, divot, dither filter) | Not done yet |
| Interlaced fields offset by a line | Not done yet. Both fields show from the same origin |

## Sound

Implemented: the AI's two buffers, played at the rate the game sets and
resampled to 48 kHz.

## Controllers and saves

Implemented: a standard controller in each of the four ports, over the
joybus.

Not implemented:

| Gap | Why not |
| --- | --- |
| Saves (EEPROM, SRAM, FlashRAM) | Not done yet. The save type isn't in the header, so a game gets none |
| Controller Pak, Rumble Pak, Transfer Pak | Not done yet |

## Compiled code

Games run their code from RDRAM, where they copy it from the cart. The
build boots the game on the interpreter for 600 frames, keeping the 4 KiB
pages of RDRAM code ran from; modules keep
the pages their interpreter ran, and report them with their misses. The
build finds the code in each page and compiles it, one version per set of
bytes, so overlays get a version each. Before a page's code runs, the
module checks that RDRAM holds what it was compiled from, and trusts that
until a store or a DMA writes one of those words. An idle loop (a branch
to itself) skips the clock to the hardware's next event, in compiled code
and the interpreter alike. Anything the build missed runs on the
interpreter: slower, never wrong. Compiled Ocarina of Time matches the
interpreter frame for frame.

Code the TLB maps is compiled the same way, as pages at the addresses the
CPU runs them at. The module looks up where in RDRAM a page is when it
runs, so a game can load it anywhere (GoldenEye keeps most of its code on
the cart and loads pages of it as they are needed). A branch whose delay
slot is on the next page runs on the interpreter.

Code that isn't where booting left it, such as overlays loaded into
memory used for other things too, is compiled to run wherever it is
loaded. Games that load code wherever there is room relocate it there, as
a linker would: jumps within it and addresses of its own code and data
move with it (Ocarina of Time loads each actor's code this way). The build
splits such code into blocks and works out from the code alone which
words would move: jumps, and addresses built with `LUI` and an immediate,
that land near the block. When the module meets code it has no page for,
it looks the words there up in an index of the blocks, ignoring the
fields that move, then checks every word of the block against memory as
it would be moved that far. A block runs only where memory holds exactly
its words, moved; a wrong guess only leaves code on the interpreter.

The RSP's microcode is compiled the same way as pages, with IMEM as one page: the
build keeps a copy of IMEM for each set of microcode it held (a graphics
task's, an audio task's, each overlay), and a module checks IMEM against
a version when something has written IMEM since. Compiled microcode goes
back to the dispatcher after each write to the SP's or DP's registers,
which can halt the RSP or load new microcode.

Where play ran code in a page booting leaves as it was, the build saves
where it started as a learned label, so later builds find it without the
misses. Code booting does not leave in RDRAM, such as overlays loaded
later, comes back only from a page a module kept.

Not compiled, so run on the interpreter:

- Code no boot or kept page saw, at any address.
- Code a jump reaches from another page through a register, until play
  shows it.
- Code run from the cart.
- Code that rewrites itself: a module keeps at most 32 copies of a page,
  and at most 32 of IMEM.

The RDP, drawing in software, is now about half of a frame's time.

## Testing

`scripts/fetch-test-roms.sh` fetches PeterLemon's tests. Each draws its
results, and is compared with its screenshot: tests that print a pass or
fail per case by how much pass and fail they show, pictures by how many
pixels differ. The ones that differ are listed with the reason.
