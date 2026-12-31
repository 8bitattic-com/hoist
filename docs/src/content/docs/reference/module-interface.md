---
title: Game module interface
description: The hoist_* exports every game module provides.
sidebar:
  order: 3
---

Every module exports the same functions. All data passes through the
module's memory, so a host can be a Web Worker, Node or wasmtime.

A module is built for `wasm32-wasip1-threads`: its memory is shared, so
that helper threads can work in it, and it imports that memory and the
few calls Rust's standard library makes. The host:

- Makes the memory: `new WebAssembly.Memory({ initial, maximum, shared:
  true })`, with the sizes the module's import of `env.memory` gives,
  then instantiates the module on it and calls its `_initialize` once.
- Supplies `wasi_snapshot_preview1`'s `random_get`, `environ_get`,
  `environ_sizes_get`, `clock_time_get`, `fd_write` (panic messages),
  `proc_exit` and `sched_yield`. Fixed bytes from `random_get` keep runs
  alike.
- Supplies `wasi`'s `thread-spawn(arg) -> tid`: start a worker that
  instantiates the same module on the same memory and calls
  `wasi_thread_start(tid, arg)`, and return a tid above 0 (or below 0
  if it can't). The module only spawns from `hoist_set_threads`.
- Ends the game if a helper's worker fails. A module can't tell that one
  did, and may wait for its work for ever.

The module waits on its helpers with atomics, which a browser's main thread may
not do: run it in a worker. In a browser, shared memory needs a cross-origin
isolated page (served with `Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Embedder-Policy: require-corp`). `web/js/module.js` is a host
that does all this.

A module of a game on discs has two custom sections besides, `hoist-index` and
`hoist-discmap`, for [loading its packed discs](./disc-format.md).
`WebAssembly.Module.customSections` reads them.

## The order of calls

To start a game:

1. `hoist_abi_version`, to know that the rest is as here, and `hoist_info`.
2. `hoist_gpu`, if the host [draws for modules](#drawing-on-the-gpu).
3. `hoist_save` for each save slot, to fill it with what was saved.
4. `hoist_set_threads` and `hoist_set_time`.
5. `hoist_init`.

Then for each frame, at the rate `hoist_info` gives:

1. `hoist_input_buttons` and `hoist_input_axis`, for each controller.
2. `hoist_run_frame`. While it returns 1, supply the disc sectors the game waits
   for, and call it again.
3. The picture and its shape, the sound, and the save slots that changed.

## Exports

| Export | Meaning |
| --- | --- |
| `hoist_abi_version() -> u32` | Interface version (3) |
| `hoist_info() -> ptr`, `hoist_info_len()` | JSON, [described below](#hoist_info). Empty when the module couldn't start: see `hoist_error` |
| `hoist_error() -> ptr`, `hoist_error_len()` | Last error text |
| `hoist_set_threads(n) -> u32` | Run work the console can split on up to `n` threads, the calling one included; returns how many there are. Call before `hoist_init`. What the game does doesn't change with it, only how fast |
| `hoist_set_time(unix_seconds: f64)` | Wall-clock time for real-time clocks: call after filling save slots, before `hoist_init` |
| `hoist_init() -> i32` | Start; 0 on success, below 0 on failure |
| `hoist_reset()` | Power-cycle, keeping saves, what is plugged into the ports, and what is held on the controllers |
| `hoist_run_frame() -> i32` | Advance one video frame; 0 on success, 1 when the game waits for disc sectors (supply them, then call again to finish the frame), below 0 when the game can't go on |

Arguments and results are 32-bit integers, except where a table says `f32`
or `f64`. A pointer is an offset into the module's memory.

:::caution
A call can grow the module's memory, and views made before it don't reach the
new part. Hosts should call first, then create views from `memory.buffer`.
:::

### Picture and sound

| Export | Meaning |
| --- | --- |
| `hoist_video() -> ptr`, `hoist_video_width()`, `hoist_video_height()` | RGBA8888 pixels. The size can change from frame to frame |
| `hoist_video_aspect() -> f32` | The width over the height at which to show the picture, [below](#the-pictures-shape). It can change from frame to frame too |
| `hoist_audio() -> ptr`, `hoist_audio_frames()` | Interleaved `f32` samples from the last frame |

#### The picture's shape

Consoles for a television count out a line's pixels each at its own rate, so their
pixels aren't square: a NES's are 8 wide to 7 tall on an NTSC television, and wider
on a PAL one. `hoist_video_aspect` gives the shape the whole picture has there,
from the console's pixel clock. It isn't always 4:3, as a picture seldom fills the
screen's lines from edge to edge: a host shows the picture at this shape, and
doesn't stretch it to the screen's. It has nothing to do with how many pixels the
picture has: a PlayStation's is the same at 320 pixels across and at 640. On
consoles with a screen of their own it is that of square pixels.

It is there before the first frame, and also when only the GPU draws the
picture and `hoist_video` has none.

### Ports and controllers

A **port** is a socket on the console. A **controller** is what one player holds.
`hoist_info` lists each port's `devices`, which are what the host can plug into it,
and each device's controllers. Input goes to controllers, by number.

| Export | Meaning |
| --- | --- |
| `hoist_input_buttons(controller, mask)`, `hoist_input_axis(controller, axis, value)` | What is held on a controller; button bit order and axis numbers from its `buttons` and `axes` in `hoist_info`. An axis value of ±32767 is full deflection |
| `hoist_rumble(controller, motor) -> f32` | How hard one of the controller's `motors` shook over the last frame, 0 to 1 |
| `hoist_port_connect(port, device)` | Optional. Plug one of the port's `devices` in, by its place in the list, or leave the port empty (-1). Each port starts with its first |
| `hoist_input_connect(controller, connected)` | Optional. Plug one controller in (1) or unplug it (0), so that an adapter for several can have gaps. All start plugged in |

A controller's number belongs to its place, and nothing that is plugged in
elsewhere changes it. Numbers can have gaps: a PlayStation's second port starts at
4, as the first may have an adapter for four. A host that numbers players takes the
controllers there are, in order of number.

A port can be changed at any time. What is held on a controller, and whether it is
plugged in, is kept by its number, also while it isn't there. If several of a port's
devices have a controller of the same number, its buttons have the same bits in
each. Consoles with built-in controls ignore `hoist_port_connect` and
`hoist_input_connect`.

### Saves

| Export | Meaning |
| --- | --- |
| `hoist_save(slot) -> ptr`, `hoist_save_size(slot)` | A save slot's memory, which stays at one address, to read and to fill |
| `hoist_save_dirty(slot) -> u32` | 1 once per change |

`hoist_info` lists the slots. A real-time clock is one too.

### Discs

A game on a disc gets the disc's sectors from the host: `hoist_run_frame`
stops part way through a frame to ask for them, and carries on when called
again. A game on several discs starts with the first in the drive.

| Export | Meaning |
| --- | --- |
| `hoist_media_first() -> u32`, `hoist_media_count() -> u32` | The disc sectors the game waits for: the first, and how many from there it would like. The host can supply fewer |
| `hoist_media_buffer(bytes) -> ptr`, `hoist_media_supply(first)` | Fill the buffer with whole sectors from `first`, of the disc in the drive, then hand them over |
| `hoist_media_next() -> i32` | Optional. The sector the drive is on its way to, or -1 when it isn't seeking. Ask after each frame: the game will most likely read from there, a PlayStation's in 0.05 to 0.9 seconds, so a host that loads from far away should start now |
| `hoist_media_disc() -> i32` | The disc in the drive, or that it is closing on, from 0 as in `media.discs`; -1 with the lid open |
| `hoist_media_insert(disc)` | Change discs: put `disc` in, opening the lid a while first if it is closed, or (-1) open the lid and leave it open |

A host that loads discs over a network can read them in
[hoist's own format](./disc-format.md).

### Misses

| Export | Meaning |
| --- | --- |
| `hoist_misses() -> ptr`, `hoist_misses_len()` | A whole [misses file](./labels.md#misses-files): every instruction that was not compiled and ran through the interpreter, and the pages of RAM they ran from. Call `hoist_misses` first. Both work after the module crashed (a call ended in a trap), when nothing else does |
| `hoist_misses_version() -> u32` | Changes whenever the misses do, so a host need only call `hoist_misses` then |

### GPU

| Export | Meaning |
| --- | --- |
| `hoist_gpu(level) -> u32` | Optional. Draw through the host's GPU at up to `level` ([below](#drawing-on-the-gpu)); returns the level the module uses. Call before `hoist_init` |
| `hoist_gpu_ring() -> ptr`, `hoist_gpu_ring_len()` | Where the module writes its GPU work, at a level above 0 |
| `hoist_gpu_shaders() -> ptr`, `hoist_gpu_shaders_len()` | JSON: the module's shaders, for its GPU work |

## hoist_info

| Field | |
| --- | --- |
| `abi`, `hoist` | The interface's version, and hoist's |
| `console`, `model` | The console's id, such as `gb`, and which one the game runs as, such as `cgb` or `pal` |
| `title`, `sha1` | The game's name, and its ROM's SHA-1, to keep its saves and misses by |
| `video` | `width`, `height`, `fps`, and `format` (`rgba8888`) |
| `audio` | `sample_rate`, `channels`, and `format` (`f32`) |
| `ports` | Each port's `devices`, the first of which is there at the start. Each has its name (`device`), such as `pad`, and its `controllers`: their `number`, and the names of their `buttons`, in bit order from bit 0, and of their `axes` and `motors`, numbered from 0 |
| `saves` | Each save slot: its number (`slot`), `kind`, such as `cart_ram`, `memory_card` or `rtc`, `size` in bytes, and whether it has a `battery`, without which a console forgets it |
| `media` | For a game on discs, the `sector_size` and the `discs`, each with its `files` (names and sizes, end to end). `files` repeats the first disc's. Otherwise null |

The motors of a controller with two are `large`, a heavy one that shakes slowly, and
`small`, a light one that shakes fast. One that has a motor of only one kind calls it
`motor`.

## Drawing on the GPU

A host offers a module a level, by what it can draw with, and the module
takes the highest it can use, up to that:

| Level | The host has | The module |
| --- | --- | --- |
| 0 | Anything | Draws each picture itself, and hands it over through `hoist_video` |
| 1 | WebGL2 or WebGPU | May draw with passes of its own vertex and fragment shaders |
| 2 | WebGPU | May use compute shaders as well (no module does yet) |

A module without `hoist_gpu` is at level 0. Above it, `hoist_video` may not
hold the picture, and then the width and height are 0. `hoist_video_aspect` still
gives its shape. Offered with 256 added to
the level, a module also makes each picture itself and hands it over, to check
the GPU's against.

**Shaders.** `hoist_gpu_shaders` lists them (`shaders`), in the order
draw commands number them. Each has its `name`, its `wgsl` and entry
points (`vertex`, `fragment`), and `glsl`: the same as GLSL ES 3.00 for
WebGL2, the two stages' source, and `bindings`, each binding's number,
`kind` (`uniform` or `texture`) and the GLSL `names` it has (GLSL in
WebGL2 has no binding numbers). A shader is one pass over a whole target:
its vertex entry point covers it from `vertex_index` alone (three
vertices), and its inputs are bound in group 0, from 0, in the order a
draw command lists them. Its clip space is the same in both languages, so
a pass draws a texture's first row at the top.

**The ring.** The module writes its GPU work into the ring, in its shared
memory, a frame at a time; the host reads it there. It is `u32` words: a header
of four (the module's write position, the host's read position, the data's size
in words, and how many frames were dropped), then the data. Positions are word
offsets into the data, and wrap at its size; equal ones mean the ring is empty,
and the host moves its read position on past what it has run. A frame goes in
whole, or, when the ring has no room, not at all: it stands alone, declaring
the textures it uses, so the next one draws correctly without it, and a host
can pass over frames it has no time to show, running only the newest. Records
are `[op, words, ...]`, `words` counting the whole record; one never wraps, and
op 0 in its place means the next record is at the start.

| Op | Record | Meaning |
| --- | --- | --- |
| 1 | `id, width, height, format` | A texture, made or remade at this size: 1 RGBA 8 bits each (the only kind a pass draws into), 2 one 16-bit unsigned integer, 3 one 32-bit |
| 2 | `id, x, y, width, height, texels...` | Texels for an area, row by row, packed little-endian (2 or 4 bytes each), padded to a word |
| 3 | `id, words...` | A uniform buffer's contents |
| 4 | `shader, target, count, ids...` | A pass of `shader` over texture `target`, with bindings 0, 1, ... the textures and uniform buffers `ids` |
| 5 | `id` | Show texture `id` as the frame's picture |
| 6 | `number` | The frame's end, and its number, counting every frame from 1, dropped ones included |

Ids name textures and uniform buffers alike. `web/js/screen.js` is a host
that runs the ring on WebGPU or WebGL2.

