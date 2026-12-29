# 15. Run the same tests locally and in CI

Status: Accepted, 2026-12-28

## Context

The PlayStation and Game Boy Advance need a BIOS, and the real ones can't be
published, so tests that used them ran only on a machine that had them. Tests whose ROMs
were missing were skipped. And test ROMs came from where each suite is published,
which sometimes refused CI's downloads.

## Decision

Every test runs everywhere, on files anyone can fetch.

- **BIOS:** free ones, OpenBIOS and Cult of GBA's. A real one is only for playing.
- **Missing ROMs:** the test fails, and says what to fetch.
- **Test ROMs:** archives on a host of our own, checked by SHA-256. A changed
  archive gets a new version number and never replaces the old.
- **Programs from others:** built from a pinned source with our own Dockerfile
  where we can, as OpenBIOS is.

## Alternatives

- **Real BIOS files locally, free ones in CI:** tests more, but what fails on one
  machine isn't seen on the other.
- **Cache the original downloads in CI:** we did, but a cache that has expired
  still needs the original host.

## Consequences

- A pass locally means a pass in CI, as far as the machines agree.
- Behaviour only a real BIOS shows isn't tested.
- Changing a test ROM takes an upload before the push that names it.

[Running the tests](../src/content/docs/guides/tests.md) has the commands.

## Revisit if

A bug gets through that only a real BIOS would have shown.
