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

Name consoles to fetch only theirs, as in `scripts/fetch-test-roms.sh gb n64`,
and test one alone with `cargo test --release -p 'hoist-nes*'`. A test whose
ROMs are missing fails, and says what to fetch. The PlayStation's and the Game
Boy Advance's come with a free BIOS to run on,
[OpenBIOS](https://github.com/pcsx-redux/nugget/tree/main/openbios) and
[Cult of GBA's](https://github.com/Cult-of-GBA/BIOS).

The archives come from `test-roms.8bitattic.com` and are checked against the
SHA-256 in the script. `scripts/pack-test-roms.sh` made them from where each
suite is published, with its licence in `licences/`. It builds OpenBIOS and its
sound tests from their source, in Docker, with `scripts/openbios.Dockerfile`. To change one, run it with
the next version (`scripts/pack-test-roms.sh 2 nes`), upload
`out/test-roms/nes/roms-v2.tar.gz` as `nes/roms-v2.tar.gz`, and put the line it
prints in `scripts/fetch-test-roms.sh`.

Each [console's page](../compatibility/index.md) lists the suites it runs and
what passes. A test known to fail is listed with the suite, which fails if
another one does, or if a known failure passes.

## Comparing compiled code with the interpreter

`hoist-compiled-tests` builds some of the test ROMs as `hoist build` does a
game, runs each both ways at once, and compares them after every frame: the
picture, sound and saves, the CPU's registers and cycles, and the console's
memories and other processors, such as the Nintendo 64's FPU. The PlayStation's
is OpenBIOS, up to its menu. The Mega Drive has no free one that suits: it runs
two made up games, one of random instructions and one whose Z80 changes the
68000's code. The PlayStation has a made up game of random instructions too,
which also rewrites its own code. The Nintendo 64 has two: random FPU
instructions, and an RSP that reads what the CPU keeps writing.
It is part of `cargo test --release`; for one console:

```sh
cargo test --release -p hoist-compiled-tests --no-default-features --features sms
```

The ROMs are listed in `crates/build/compiled-tests/build/roms.rs`.

`diff` does the same with one game, then times each way. It takes the Rust a
build generated, which `--work` keeps:

```sh
cargo run --release -p hoist-cli -- build --work work game.gbc
HOIST_ROM=game.gbc HOIST_GEN=work/hoist-gen \
    cargo run --release -p hoist-module --features gb --example diff -- 5000
```

The feature, here and above, is the console's id: `gb`, `nes`, `snes`, `ps1`,
`n64`, `sms`, `genesis` or `gba`. A PlayStation or Game Boy Advance game's
`HOIST_ROM` is `work/hoist-game/rom.bin`, which has the BIOS in it. The top
of `crates/runtime/module/examples/diff.rs` lists its options, such as buttons
to press.
