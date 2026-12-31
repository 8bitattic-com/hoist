# hoist

Recompiles console ROMs ahead of time into WebAssembly modules. Start with
[how it works](docs/src/content/docs/internals/how-it-works.md) and the
[repository layout](docs/src/content/docs/internals/layout.md).

## Commands

```sh
scripts/fetch-test-roms.sh nes              # a console's free test ROMs; all without a name
cargo test --release -p 'hoist-nes*'        # one console
cargo test --release                        # everything
cargo test --release -p hoist-compiled-tests --no-default-features --features nes
                                            # its compiled code against the interpreter
cargo run --release -p hoist-cli -- build "<game folder>"
cd docs && pnpm install && pnpm build       # the documentation site; do it before committing a page
```

## Rules

- Never commit anything that comes from a game: ROMs, BIOSes, modules, libraries
  (`.labels`, `.pages`), packed discs, misses files or recordings of disc reads.
  This repository is public.
- Build crates may use runtime crates, never the other way round.
- Nothing is specific to one game. Every optimisation is a generic pass. Only what a
  dump doesn't say, such as the kind of save its cartridge has, may be looked up by game.
- Compiled code must do exactly what the interpreter does, cycles included.
- `main` has a linear history: rebase and fast-forward, no merge commits.
- When behaviour changes, update its page in `docs/src/content/docs/`.

## Decisions

[docs/decisions/](docs/decisions/README.md) says why hoist is the way it is. Before
changing something a decision covers, read it; if the change goes against it,
say so first.

When we decide something that turned down a real alternative, and it would be
costly to reverse or look wrong without its reason, add a decision in the same
commit. Its README says how.

| Area | Decisions |
| --- | --- |
| Crates and dependencies | [1](docs/decisions/0001-group-crates-by-role.md), [2](docs/decisions/0002-small-utilities-of-our-own.md) |
| Interpreter, code in RAM, learning from play | [3](docs/decisions/0003-interpreter-in-every-module.md), [10](docs/decisions/0010-compile-ram-code-on-every-console.md), [13](docs/decisions/0013-build-without-running-the-game.md), [20](docs/decisions/0020-interpret-sound-processors.md) |
| The command, a game's folders | [23](docs/decisions/0023-one-command-one-folder.md) |
| Compiling games, releases | [16](docs/decisions/0016-generate-rust.md), [17](docs/decisions/0017-image-with-the-rust-compiler.md), [18](docs/decisions/0018-a-game-as-many-crates.md) |
| Labels and libraries | [4](docs/decisions/0004-one-labels-format.md), [12](docs/decisions/0012-libraries-outside-the-repository.md) |
| Module interface, threads, GPU | [7](docs/decisions/0007-require-shared-memory.md), [8](docs/decisions/0008-one-module-interface.md), [9](docs/decisions/0009-one-module-per-game.md), [11](docs/decisions/0011-nintendo-64-rdp-in-software.md), [24](docs/decisions/0024-controllers-have-fixed-numbers.md) |
| Console models and memory, Nintendo 64 | [5](docs/decisions/0005-one-model-of-each-console.md), [6](docs/decisions/0006-nintendo-64-low-level.md), [11](docs/decisions/0011-nintendo-64-rdp-in-software.md), [19](docs/decisions/0019-64-kib-for-every-mmc5-game.md), [25](docs/decisions/0025-nes-region-from-the-files-name.md), [26](docs/decisions/0026-list-mmc1-boards-with-more-ram.md) |
| Discs | [14](docs/decisions/0014-one-disc-format.md), [23](docs/decisions/0023-one-command-one-folder.md), [22](docs/decisions/0022-refuse-libcrypt-discs-without-their-sbi.md) |
| PlayStation sound and drive timing | [21](docs/decisions/0021-play-the-reverb-on-while-it-is-off.md) |
| Tests | [15](docs/decisions/0015-same-tests-everywhere.md) |
