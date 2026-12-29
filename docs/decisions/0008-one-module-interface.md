# 8. One module interface for every console

Status: Accepted, 2026-12-22

## Context

Consoles differ in their controllers, discs, screens and what they can draw on a
GPU. Each difference could become a case in every host.

## Decision

Every module exports the same `hoist_*` functions. A console's quirks stay in its
runtime: input, for one, always takes the same path, and the runtime knows what it
means. A module describes itself in `hoist_info`, and a host reads that rather
than the console's name.

The GPU follows the same rule. The host offers a level by what it has, and the
module sends its own shaders and commands, not knowing whether WebGPU or WebGL2
runs them.

## Alternatives

- **Exports for each console:** simpler for the first console that needs one, but
  every host then has to learn every console.

## Consequences

- A host written for one console plays the others.
- A new console's needs have to be put in general terms before they go in.
- What only some consoles have is an optional export, or a field in `hoist_info`.

The interface is in [Game module interface](../src/content/docs/reference/module-interface.md).

## Revisit if

A console needs something that can't be said in general terms.
