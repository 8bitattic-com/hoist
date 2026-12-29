# 17. Release an image with the whole Rust toolchain, and call rustc directly

Status: Accepted, 2026-12-24

## Context

Building a game [needs a Rust compiler](0016-generate-rust.md). Builds ran cargo in
hoist's repository, so whoever built a game needed both, and a network the first
time.

## Decision

`hoist bundle` makes a folder with `hoist`, the Rust toolchain and the consoles'
runtimes, compiled beforehand. A build is then only calls to `rustc`, without cargo.
A release is that folder in a Docker image, for x86-64 and ARM64.

## Alternatives

- **cargo in the image:** no code of ours to call the compiler. But cargo builds
  helper programs first, which needs a C linker, and it wants a folder it can write
  to, or it compiles the runtimes again.
- **Only the parts of Rust we use:** an image of 596 MB, not 655. But the list of
  files was ours to keep right with every Rust version.

## Consequences

- Games build with no Rust installed, no network, and nowhere to write but the
  build's own folders.
- Another image can take the folder as it is.
- `compile.rs` repeats the compiler options in `.cargo/config.toml`. A test fails if
  one is missing.
- Making the image builds a tiny game, so a Rust version that breaks this fails
  there.
- We control the final link, which `--optimise` needs: cargo ignored that setting
  for modules.

## Revisit if

The image's size matters, or cargo can build without a linker and a folder to
write to.
