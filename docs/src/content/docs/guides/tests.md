---
title: Running the tests
description: Fetch the free test ROMs and run the test suite.
sidebar:
  order: 3
---

```sh
scripts/fetch-test-roms.sh      # downloads free test ROMs into test-roms/<console>/
cargo test --release
```

Tests that need the test ROMs are skipped when they are missing. The
PlayStation tests also need a BIOS, which can't be fetched: set
`HOIST_PS1_BIOS` to a BIOS file to run them.
