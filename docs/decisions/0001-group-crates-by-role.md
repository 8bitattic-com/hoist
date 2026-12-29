# 1. Group crates by role, and split code with crates, not features

Status: Accepted, 2026-12-19

## Context

hoist is two programs that share code: the build tool, and the runtime inside
every module. Each console had one crate for both, so the tool's code was
compiled into WASM, and runtime code could call it.

## Decision

Crates are in `crates/common`, `crates/runtime` (ships in modules) and
`crates/build` (the `hoist` tool). A console has a crate in each of the last two.
Build crates may use runtime crates, never the other way round.

## Alternatives

- **A `build` feature on each console's crate:** hides the split inside a crate,
  where nothing shows which side code is on. Separate crates do the same job
  as long as they duplicate no interfaces, and they don't: build crates use the
  runtime's types.
- **A folder for each console:** keeps a console together, but a crate's place no
  longer says what may depend on it.

## Consequences

- A crate's folder says its role, and the dependency rule follows the folders.
- A console is spread over up to three folders, its CPU's being under
  `common/isa`.
- Features remain in `hoist-module` and the compiled code's tests, only to choose
  which consoles go in.

## Revisit if

A console needs the same code on both sides that doesn't belong in `common`.
