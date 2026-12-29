# 16. Generate Rust, not WASM

Status: Accepted, 2026-12-19

## Context

hoist turns a game's instructions into its own intermediate form (the IR). Something
then has to make fast WASM of that. A plain translation is full of work that isn't
needed, such as CPU flags that nothing reads.

## Decision

The build writes Rust, and the Rust compiler makes the module. LLVM, inside it, does
the optimising: which values live where, folding constants, dropping dead flags.

## Alternatives

- **Write WASM ourselves:** no compiler to carry or wait for, but we would have to
  write and maintain an optimiser to get the same speed.

## Consequences

- The same generated code can be built for the computer itself, which is how it is
  compared with the interpreter.
- Generated code and the consoles' runtimes are one language, so the compiler can
  put small runtime functions into the game's code.
- Building a game needs a Rust compiler, and takes seconds to minutes. Decisions
  [17](0017-image-with-the-rust-compiler.md) and
  [18](0018-a-game-as-many-crates.md) deal with that.
- What is slow for the Rust compiler matters to us, however odd the code looks to
  a person.

## Revisit if

Builds become too slow or too large again, and the Rust compiler is why.
