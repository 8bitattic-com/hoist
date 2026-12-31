---
title: Running the tests
description: Fetch the free test ROMs and run the test suite.
sidebar:
  order: 4
---

```sh
scripts/fetch-test-roms.sh      # downloads free test ROMs into test-roms/<console>/
cargo test --release
```

They need what [building a game](./building.md) does, and
[Node](https://nodejs.org): GitHub uses version 24.

Name consoles to fetch only theirs, as in `scripts/fetch-test-roms.sh gb n64`,
and test one alone with `cargo test --release -p 'hoist-nes*'`. A test whose
ROMs are missing fails, and says what to fetch. `HOIST_TEST_ROMS` names a folder
to read them from in place of `test-roms`. The PlayStation's and the Game
Boy Advance's come with a free BIOS to run on,
[OpenBIOS](https://github.com/pcsx-redux/nugget/tree/main/openbios) and
[Cult of GBA's](https://github.com/Cult-of-GBA/BIOS).

The archives come from `test-roms.8bitattic.com` and are checked against the
SHA-256 in the script. `scripts/pack-test-roms.sh` made them from where each
suite is published, with its licence in `licences/`. It builds OpenBIOS and its
sound tests from their source, in Docker, with `scripts/openbios.Dockerfile`.
To change one, run it with the next version (`scripts/pack-test-roms.sh 2 nes`),
upload `out/test-roms/nes/roms-v2.tar.gz` as `nes/roms-v2.tar.gz`, and put the
line it prints in `scripts/fetch-test-roms.sh`.

Each [console's page](../compatibility/index.md) lists the suites it runs and
what passes. A test known to fail is listed with the suite, which fails if
another one does, or if a known failure passes.

GitHub runs the same tests on every push to `main`, a job for each console
(`.github/workflows/tests.yml`).

## Comparing compiled code with the interpreter

`hoist-compiled-tests` builds some of the test ROMs as `hoist build` does a
game, runs each both ways at once, and compares them after every frame: the
picture, sound and saves, the CPU's registers and cycles, and the console's
memories and other processors, such as the Nintendo 64's FPU. A ROM may only stop
the console if it is listed as one that tests that. The PlayStation's is
OpenBIOS, up to its menu. The Mega Drive has no free one that suits.

They also run `hoist build` itself on one game for each console, and play the
module in Node with the web player's code for modules and discs
([below](#playing-a-module-in-node)).

Every console but the Game Boy Advance has made up games too, for what the test
ROMs don't reach:

| Console | Made up games |
| --- | --- |
| Game Boy | Two, which change their own code in RAM |
| NES | Two, the same, one of interrupts of every kind and sound, on an NTSC and a PAL console, one for most boards that writes their registers over and over and runs code in every bank, one of the unofficial instructions, and one that reads the controllers |
| Super NES | One, the same, one of timer interrupts, with code that turns interrupts off and on and waits for them, and one that reads the controllers |
| Master System | One, the same, and one that reads the picture's line all the time, also in its interrupts |
| Mega Drive | Random instructions, a Z80 that changes the 68000's code, code that changes its own bank, `STOP` with interrupts of both kinds, one with a picture and sound, and one that reads the controllers |
| PlayStation | Random instructions, some of which change their own code, and one that talks to the controllers and memory cards |
| Nintendo 64 | Random FPU instructions, an RSP that reads what the CPU keeps writing, code the TLB maps, code loaded to one address after another, and one each that saves in SRAM, flash and EEPROM |

The ones that read the controllers do it with everything that can be plugged in,
which changes while they read.

These tests are part of `cargo test --release`; for one console:

```sh
cargo test --release -p hoist-compiled-tests --no-default-features --features sms
```

The ROMs are listed in `crates/build/compiled-tests/build/roms.rs`.

### Playing a module in Node

One test for each console does what a player and a build do in turn:

1. `hoist build`, with an empty library.
2. Plays the module in Node, on two threads, pressing each button in turn, and
   compares every frame's picture and sound with the interpreter's, run outside
   WebAssembly.
3. `hoist build` again, with the misses of that play.
4. Plays that one, which must match too, and leave nothing to the interpreter
   but code that keeps rewriting itself.

The PlayStation's is a disc made up around one of the test programs, and is read
from its packed data file. The files are left in `target/tmp/module-<console>`.
To run one alone:

```sh
cargo test --release -p hoist-compiled-tests --no-default-features --features sms a_module
```

### Comparing one game

`diff` compares compiled code with the interpreter for one game, then times each
way. It takes the Rust a build generated, which `--work` keeps:

```sh
cargo run --release -p hoist-cli -- build --work work game.gbc
HOIST_ROM=game.gbc HOIST_GEN=work/hoist-gen \
    cargo run --release -p hoist-module --features gb --example diff -- 5000
```

The feature, here and above, is the console's id: `gb`, `nes`, `snes`, `ps1`,
`n64`, `sms`, `genesis` or `gba`. A PlayStation or Game Boy Advance game's
`HOIST_ROM` is `work/hoist-game/rom.bin`, which has the BIOS in it. So is a
European NES game's, as that says it is PAL. A PlayStation game needs its disc's
folder in `HOIST_MEDIA` too. The top of `crates/runtime/module/examples/diff.rs`
lists its options, such as buttons to press.
