---
title: Game module interface
description: The hoist_* exports every game module provides.
sidebar:
  order: 2
---

Every module imports nothing and exports the same functions. All data
passes through the module's memory, so a host can be a canvas page, a Web
Worker, Node or wasmtime.

A game on a disc gets the disc's sectors from the host: `hoist_run_frame`
stops part way through a frame to ask for them, and carries on when called
again. A game on several discs starts with the first in the drive, and the
host changes discs with `hoist_media_insert`.

| Export | Meaning |
| --- | --- |
| `hoist_abi_version() -> u32` | Interface version (1) |
| `hoist_info() -> ptr`, `hoist_info_len()` | JSON: console and model, title, video size and fps, audio rate and channels, controller ports and buttons, save slots, and `media`: the sector size and, in `discs`, each disc's `files` (names and sizes, end to end), or null. `media.files` repeats the first disc's |
| `hoist_init() -> i32` | Start; 0 on success. Fill save slots first |
| `hoist_reset()` | Power-cycle, keeping saves |
| `hoist_run_frame() -> i32` | Advance one video frame; 0 on success, 1 when the game waits for disc sectors (supply them, then call again to finish the frame) |
| `hoist_media_first() -> u32`, `hoist_media_count() -> u32` | The disc sectors the game waits for: the first, and how many from there it would like |
| `hoist_media_buffer(bytes) -> ptr`, `hoist_media_supply(first)` | Fill the buffer with whole sectors from `first`, of the disc in the drive, then hand them over |
| `hoist_media_disc() -> i32` | The disc in the drive, or that it is closing on, from 0 as in `media.discs`; -1 with the lid open |
| `hoist_media_insert(disc)` | Change discs: put `disc` in, opening the lid a while first if it is closed, or (-1) open the lid and leave it open |
| `hoist_video() -> ptr`, `hoist_video_width()`, `hoist_video_height()` | RGBA8888 pixels |
| `hoist_audio() -> ptr`, `hoist_audio_frames()` | Interleaved `f32` samples from the last frame |
| `hoist_input_buttons(port, mask)`, `hoist_input_axis(port, axis, value)` | Controller input; button bit order and axis numbers from the port's `buttons` and `axes` in `hoist_info`. An axis value of ±32767 is full deflection |
| `hoist_input_connect(port, connected)` | Optional. Plug a controller into the port (1) or unplug it (0), leaving the port empty as the console sees it. Every port starts with one plugged in; consoles with built-in controls ignore it |
| `hoist_save(slot) -> ptr`, `hoist_save_size(slot)`, `hoist_save_dirty(slot)` | Save memory; `dirty` returns 1 once per change |
| `hoist_set_time(unix_seconds)` | Wall-clock time for real-time clocks: call after filling save slots, before `hoist_init` |
| `hoist_rumble(port) -> f32` | Controller vibration over the last frame, 0 to 1 |
| `hoist_misses() -> ptr`, `hoist_misses_len()` | JSON: every instruction that was not compiled and ran through the interpreter, which builds learn from, and on the PlayStation (`pages`) the 4 KiB pages of RAM they ran from, in base64. Call `hoist_misses` first |
| `hoist_misses_version() -> u32` | Changes whenever the misses do, so a host need only call `hoist_misses` then |
| `hoist_error() -> ptr`, `hoist_error_len()` | Last error text |

:::caution
A call can grow the module's memory, which detaches existing JavaScript
views of it. Hosts should call first, then create views.
:::
