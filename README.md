![hoist: a Rust ROM recompiler for the browser](docs/public/hoist-og.jpg)

hoist recompiles console ROMs ahead of time into self-contained WebAssembly
game modules. The game's own code is translated to WASM and runs directly,
not inside a CPU emulator. The module carries a runtime for the console's
hardware, and every module, for every console, exposes the same `hoist_*`
interface. It runs Game Boy, Game Boy Color, Game Boy Advance, NES, Super NES,
Nintendo 64, PlayStation, Master System, Game Gear and Mega Drive games.

hoist is at an early version: its files and interface can still change.

**ROMs, BIOSes, built modules, misses files and libraries never go in this
repository** (they contain or derive from the game). `.gitignore` excludes
them.

## Documentation

The documentation is at **https://8bitattic-com.github.io/hoist/**:

- [Compatibility](https://8bitattic-com.github.io/hoist/compatibility/): what
  works on each console, and the gaps
- [Building a game](https://8bitattic-com.github.io/hoist/guides/building/),
  [playing it](https://8bitattic-com.github.io/hoist/guides/playing/), and the
  [Docker image](https://8bitattic-com.github.io/hoist/guides/docker/)
- [How it works](https://8bitattic-com.github.io/hoist/internals/how-it-works/)
  and the [repository layout](https://8bitattic-com.github.io/hoist/internals/layout/)
- [The hoist command](https://8bitattic-com.github.io/hoist/reference/command/),
  [libraries and misses](https://8bitattic-com.github.io/hoist/reference/labels/),
  the [game module interface](https://8bitattic-com.github.io/hoist/reference/module-interface/)
  and the [disc format](https://8bitattic-com.github.io/hoist/reference/disc-format/)
- [Decisions](docs/decisions/README.md): why hoist is the way it is

Its source is in `docs/`. To run it locally: `cd docs && pnpm install && pnpm dev`.

## Quick start

hoist runs on Linux, and needs Rust 1.100 or newer with the threaded WASM
target (`rustup target add wasm32-wasip1-threads`). From this folder:

```sh
cargo run --release -p hoist-cli -- build game.gbc   # writes game.wasm beside the ROM
cargo run --release -p hoist-cli -- serve web        # then open http://localhost:8064/
```

Code the build didn't find runs on the module's interpreter, and the player
lists it. Download that list into a folder, and build the game again with it:

```sh
cargo run --release -p hoist-cli -- learn --delete game.gbc misses
cargo run --release -p hoist-cli -- build game.gbc
```

PlayStation and Nintendo 64 games are slow until this has been done once. A
PlayStation or Game Boy Advance game also needs its console's BIOS, given to each
command with `--bios`.

With Docker instead of Rust, on x86-64 or ARM64:

```sh
docker build -t hoist .
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/roms" hoist build game.gbc
```

## Tests

```sh
scripts/fetch-test-roms.sh      # downloads free test ROMs into test-roms/<console>/
cargo test --release
```

A test whose ROMs are missing fails, and says what to fetch.

## Licence

[MIT](LICENSE). It covers hoist, not the games: a module you build contains the
game it was built from.
