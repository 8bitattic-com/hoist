![hoist: a Rust ROM recompiler for the browser](docs/public/hoist-og.jpg)

hoist recompiles console ROMs ahead of time into self-contained WebAssembly
game modules. The game's own code is translated to WASM and runs directly,
not inside a CPU emulator. The module carries a runtime for the console's
hardware, and every module, for every console, exposes the same `hoist_*`
interface. It runs Game Boy, Game Boy Color, NES, Super NES and PlayStation
games, and is starting on the Nintendo 64.

**ROMs, built modules, misses files and library folders never go in this
repository** (they contain or derive from the game). `.gitignore` excludes
them.

## Documentation

The documentation is at **https://8bitattic-com.github.io/hoist/**:

- [Compatibility](https://8bitattic-com.github.io/hoist/compatibility/): what
  works on each console, and the gaps
- [Building a game](https://8bitattic-com.github.io/hoist/guides/building/)
  and [playing it](https://8bitattic-com.github.io/hoist/guides/playing/)
- [How it works](https://8bitattic-com.github.io/hoist/internals/how-it-works/)
  and the [repository layout](https://8bitattic-com.github.io/hoist/internals/layout/)
- [The game module interface](https://8bitattic-com.github.io/hoist/reference/module-interface/)
  and [labels format](https://8bitattic-com.github.io/hoist/reference/labels/)

Its source is in `docs/`. To run it locally: `cd docs && pnpm install && pnpm dev`.

## Quick start

Needs Rust 1.100 or newer with the threaded WASM target
(`rustup target add wasm32-wasip1-threads`).

```sh
mkdir game
cargo run --release -p hoist-cli -- build --library game --work game-build -o game.wasm game.gbc
```

Then serve the player with `cargo run --release -p hoist-cli -- serve web`,
open http://localhost:8064/ and open the module.

## Tests

```sh
scripts/fetch-test-roms.sh      # downloads free test ROMs into test-roms/<console>/
cargo test --release
```

Tests that need the test ROMs are skipped when they are missing.
