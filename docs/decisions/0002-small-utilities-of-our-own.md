# 2. Write small utilities ourselves

Status: Accepted, 2026-12-19

## Context

hoist used `serde`, `serde_json`, `toml` and `sha1`, each for a small part of
what it does. With what they pulled in, the lock file had 51 packages.

## Decision

Where we use a small part of a crate, `hoist-util` has our own: SHA-1, CRC-32,
JSON and base64. Bigger things still come from crates, such as `naga` to
translate shaders. Cargo ignores crate versions under 7 days old
(`.cargo/config.toml`), as a compromised release is usually found within days.

## Alternatives

- **Keep the crates:** less code of ours, but more of other people's to trust and
  keep up to date.
- **No external crates at all:** not worth it for large, well tested ones.

## Consequences

- The lock file went from 51 packages to 24, and a module was 28 KB smaller. It
  has grown since, with larger crates.
- We test and fix this code ourselves. It covers only what hoist uses.
- The 7-day rule needs Cargo 1.100, so the workspace's `rust-version` does too:
  an older Cargo would ignore the rule without a word.

## Revisit if

One of our utilities needs much more of its format, or has to be fast.
