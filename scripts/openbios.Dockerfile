# OpenBIOS, a free PlayStation BIOS for the tests, built from its source with
# Debian's MIPS compiler. Writes openbios.bin and its LICENSE to <folder>:
#
#   docker build -o <folder> - < scripts/openbios.Dockerfile
#
# Everything is pinned, so it always makes the same file: the image, the date
# of Debian's packages, and the source.

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS build
RUN rm -f /etc/apt/sources.list.d/* \
 && echo 'deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/20261220T000000Z trixie main' \
      > /etc/apt/sources.list \
 && apt-get update \
 && apt-get install -y --no-install-recommends \
      gcc-mipsel-linux-gnu libc6-dev-mipsel-cross make
ADD --checksum=sha256:2ef5cc5bd3c3f56cf28bc872ad3aef8b81a732574f00fe3994ad527417d9efd8 \
    --chmod=644 \
    https://codeload.github.com/pcsx-redux/nugget/tar.gz/cc70090b1b9bc0e7342c138e2928ba2480b4ec59 \
    /nugget.tar.gz
# The source is unpacked and built without root or the network.
RUN install -d -o nobody /build /out
USER nobody
WORKDIR /build
RUN --network=none tar -xzf /nugget.tar.gz --strip-components=1
# Its plainer menu, which is C alone.
RUN --network=none make -C openbios -j"$(nproc)" \
      PREFIX=mipsel-linux-gnu FORMAT=elf32-tradlittlemips OPENBIOS_SHELL=shell \
 && cp openbios/openbios.bin LICENSE /out

FROM scratch
COPY --from=build /out /
