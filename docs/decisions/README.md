# Decisions

Why hoist is the way it is, one decision to a file (architecture decision
records). What hoist does is in the [documentation](../src/content/docs/); these
say why, and what was turned down.

| | Decision | Status |
| --- | --- | --- |
| [1](0001-group-crates-by-role.md) | Group crates by role, and split code with crates, not features | Accepted |
| [2](0002-small-utilities-of-our-own.md) | Write small utilities ourselves | Accepted |
| [3](0003-interpreter-in-every-module.md) | Carry the interpreter in every module | Accepted |
| [4](0004-one-labels-format.md) | Read only hoist's own labels format | Accepted |
| [5](0005-one-model-of-each-console.md) | No choice of console model | Accepted |
| [6](0006-nintendo-64-low-level.md) | Run the Nintendo 64's real microcode | Accepted |
| [7](0007-require-shared-memory.md) | Require shared memory | Accepted |
| [8](0008-one-module-interface.md) | One module interface for every console | Accepted |
| [9](0009-one-module-per-game.md) | Keep a game and its runtime in one module | Accepted |
| [10](0010-compile-ram-code-on-every-console.md) | Compile code in RAM on every console | Accepted |
| [11](0011-nintendo-64-rdp-in-software.md) | Keep the Nintendo 64's RDP in software | Accepted |
| [12](0012-libraries-outside-the-repository.md) | Keep games' libraries out of the repository | Accepted |
| [13](0013-build-without-running-the-game.md) | Never run the game to build it | Accepted |
| [14](0014-one-disc-format.md) | One disc format of our own, loaded in pieces | Accepted |
| [15](0015-same-tests-everywhere.md) | Run the same tests locally and in CI | Accepted |
| [16](0016-generate-rust.md) | Generate Rust, not WASM | Accepted |
| [17](0017-image-with-the-rust-compiler.md) | Release an image with the whole Rust toolchain, and call rustc directly | Accepted |
| [18](0018-a-game-as-many-crates.md) | Compile a game as many small crates | Accepted |
| [19](0019-64-kib-for-every-mmc5-game.md) | Give every MMC5 game 64 KiB of RAM | Accepted |
| [20](0020-interpret-sound-processors.md) | Interpret the sound processors | Accepted |
| [21](0021-play-the-reverb-on-while-it-is-off.md) | Play the PlayStation's reverb buffer on while the reverb is off | Accepted |
| [22](0022-refuse-libcrypt-discs-without-their-sbi.md) | Refuse to build a LibCrypt game without its `.sbi` | Accepted |
| [23](0023-one-command-one-folder.md) | Build a game with one command, from one folder to another | Accepted |
| [24](0024-controllers-have-fixed-numbers.md) | Give controllers fixed numbers, apart from ports | Accepted |
| [25](0025-nes-region-from-the-files-name.md) | Take a NES game's region from its file's name | Accepted |
| [26](0026-list-mmc1-boards-with-more-ram.md) | List the few MMC1 games with more than 8 KiB of RAM | Accepted |

## Adding one

Write one when a decision turned down a real alternative, and would be costly to
reverse or looks wrong without its reason. Bug fixes and optimisations belong in
commit messages.

Copy [the template](template.md) to the next number, add it to the table, and
commit it with the change it explains. About 20 lines is enough. Give only
reasons that were the reasons at the time, and measurements with what they
measured.

Don't rewrite a decision that has changed. Write a new one, and set the old
one's status to `Superseded by [n](file.md)`. This repository is public: leave
out private plans, and anything about one person's machine.
