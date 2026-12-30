---
title: Game module interface
description: The hoist_* exports every game module provides.
sidebar:
  order: 2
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

The module waits on its helpers with atomics, which a browser's main thread may
not do: run it in a worker. In a browser, shared memory needs a cross-origin
isolated page (served with `Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Embedder-Policy: require-corp`). `web/js/module.js` is a host
that does all this.

A game on a disc gets the disc's sectors from the host: `hoist_run_frame`
stops part way through a frame to ask for them, and carries on when called
again. A game on several discs starts with the first in the drive, and the
host changes discs with `hoist_media_insert`.

| Export | Meaning |
| --- | --- |
| `hoist_abi_version() -> u32` | Interface version (2) |
| `hoist_info() -> ptr`, `hoist_info_len()` | JSON: hoist's version (`hoist`), the interface's (`abi`), console and model, title, the ROM's SHA-1 (`sha1`), video size, fps and format, audio rate, channels and format, each controller port's `device`, `buttons` and `axes`, save slots, and `media`: the sector size and, in `discs`, each disc's `files` (names and sizes, end to end), or null. `media.files` repeats the first disc's. Empty when the module couldn't start: see `hoist_error` |
| `hoist_set_threads(n) -> u32` | Run work the console can split on up to `n` threads, the calling one included; returns how many there are. Call before `hoist_init`. What the game does doesn't change with it, only how fast |
| `hoist_init() -> i32` | Start; 0 on success, below 0 on failure. Fill save slots first |
| `hoist_reset()` | Power-cycle, keeping saves, which controllers are plugged in, and what is held on them |
| `hoist_run_frame() -> i32` | Advance one video frame; 0 on success, 1 when the game waits for disc sectors (supply them, then call again to finish the frame), below 0 when the game can't go on |
| `hoist_media_first() -> u32`, `hoist_media_count() -> u32` | The disc sectors the game waits for: the first, and how many from there it would like |
| `hoist_media_next() -> i32` | Optional. The sector the drive is on its way to, or -1 when it isn't seeking. Ask after each frame: the game will most likely read from there, a PlayStation's in 0.05 to 0.9 seconds, so a host that loads from far away should start now |
| `hoist_media_buffer(bytes) -> ptr`, `hoist_media_supply(first)` | Fill the buffer with whole sectors from `first`, of the disc in the drive, then hand them over |
| `hoist_media_disc() -> i32` | The disc in the drive, or that it is closing on, from 0 as in `media.discs`; -1 with the lid open |
| `hoist_media_insert(disc)` | Change discs: put `disc` in, opening the lid a while first if it is closed, or (-1) open the lid and leave it open |
| `hoist_video() -> ptr`, `hoist_video_width()`, `hoist_video_height()` | RGBA8888 pixels |
| `hoist_audio() -> ptr`, `hoist_audio_frames()` | Interleaved `f32` samples from the last frame |
| `hoist_input_buttons(port, mask)`, `hoist_input_axis(port, axis, value)` | Controller input; button bit order and axis numbers from the port's `buttons` and `axes` in `hoist_info`. An axis value of ±32767 is full deflection |
| `hoist_input_connect(port, connected)` | Optional. Plug a controller into the port (1) or unplug it (0), leaving the port empty as the console sees it. Every port starts with one plugged in; consoles with built-in controls ignore it |
| `hoist_save(slot) -> ptr`, `hoist_save_size(slot)`, `hoist_save_dirty(slot)` | Save memory, which stays at one address; `dirty` returns 1 once per change |
| `hoist_set_time(unix_seconds: f64)` | Wall-clock time for real-time clocks: call after filling save slots, before `hoist_init` |
| `hoist_rumble(port) -> f32` | Controller vibration over the last frame, 0 to 1 |
| `hoist_misses() -> ptr`, `hoist_misses_len()` | JSON: every instruction that was not compiled and ran through the interpreter, which builds learn from, and (`pages`) the pages of RAM they ran from, in base64: 4 KiB on the PlayStation and Nintendo 64, 256 bytes on the others, with a few bytes after for an instruction that runs past the end. It is a whole [misses file](./labels.md#misses-files). Each page's `ran` lists where its instructions started, as the console numbers code: on the Super NES, the CPU's mode (M, X and E) above the 24-bit address, as code in RAM decodes by it. Call `hoist_misses` first. Both work after the module crashed (a call ended in a trap), when nothing else does |
| `hoist_misses_version() -> u32` | Changes whenever the misses do, so a host need only call `hoist_misses` then |
| `hoist_error() -> ptr`, `hoist_error_len()` | Last error text |
| `hoist_gpu(level) -> u32` | Optional. Draw through the host's GPU at up to `level` (below); returns the level the module uses. Call before `hoist_init` |
| `hoist_gpu_ring() -> ptr`, `hoist_gpu_ring_len()` | Where the module writes its GPU work, at a level above 0 |
| `hoist_gpu_shaders() -> ptr`, `hoist_gpu_shaders_len()` | JSON: the module's shaders, for its GPU work |

Arguments and results are 32-bit integers, except where the table says `f32`
or `f64`. A pointer is an offset into the module's memory.

:::caution
A call can grow the module's memory, and views made before it don't reach the
new part. Hosts should call first, then create views from `memory.buffer`.
:::

## Drawing on the GPU

A host offers a module a level, by what it can draw with, and the module
takes the highest it can use, up to that:

| Level | The host has | The module |
| --- | --- | --- |
| 0 | Anything | Draws each picture itself, and hands it over through `hoist_video` |
| 1 | WebGL2 or WebGPU | May draw with passes of its own vertex and fragment shaders |
| 2 | WebGPU | May use compute shaders as well (no module does yet) |

A module without `hoist_gpu` is at level 0. Above it, `hoist_video` may not
hold the picture, and then the width and height are 0; offered with 256 added to the level, a
module keeps handing over each picture as it makes it itself too, to check the
GPU's against.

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

