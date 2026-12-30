---
title: Docker image
description: Build games without installing Rust, on x86-64 or ARM64.
sidebar:
  order: 3
---

hoist's Docker image builds games without Rust installed and with no network. It
runs on x86-64 and ARM64. Each release is published on GitHub:

```sh
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/roms" \
    ghcr.io/8bitattic-com/hoist build game.gbc
```

The image's command is `hoist`, and it works in `/roms`, where this puts the
current folder. Games, BIOSes and misses files have to be in that folder. Every
[command](../reference/command.md) runs the same way but `serve` and `bundle`,
which need the repository. `latest` is the newest release, and each has its
version as a tag, such as `:0.1.0`.

To make the image from the repository instead:

```sh
docker build -t hoist .
```

Another image can take `/opt/hoist` from this one as it is. It needs glibc 2.34
or newer, libgcc and zlib:

```dockerfile
COPY --from=ghcr.io/8bitattic-com/hoist /opt/hoist /opt/hoist
```
