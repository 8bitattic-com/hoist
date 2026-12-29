# OpenBIOS, a free PlayStation BIOS for the tests, and the sound tests that come
# with it, built from their source with Debian's MIPS compiler. Writes
# bios/openbios.bin and nugget/spu/<test>.exe to <folder>:
#
#   docker build -o <folder> - < scripts/openbios.Dockerfile
#
# Everything is pinned, so it always makes the same files: the image, the date
# of Debian's packages, and the sources.

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS build
RUN rm -f /etc/apt/sources.list.d/* \
 && echo 'deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/20261220T000000Z trixie main' \
      > /etc/apt/sources.list \
 && apt-get update \
 && apt-get install -y --no-install-recommends \
      g++-mipsel-linux-gnu gcc-mipsel-linux-gnu libc6-dev-mipsel-cross make
ADD --checksum=sha256:28e7b5793fa7a339597eb8820b9c1f933ea2b6593c42211cb4ad146b2f620c0c \
    --chmod=644 \
    https://codeload.github.com/pcsx-redux/nugget/tar.gz/8ef38900f8a4e1b717d082f67cc7c7f6711c4bca \
    /nugget.tar.gz
# What the tests are written with.
ADD --checksum=sha256:395308e5d8254f3a2bc55d6ec5151cc6ca728c0697c191544e0643b4272ec5d1 \
    --chmod=644 \
    https://codeload.github.com/pcsx-redux/libcester/tar.gz/1875a92cb29822999642dfb7bfd881eb1247999a \
    /libcester.tar.gz
# The sources are unpacked and built without root or the network.
RUN install -d -o nobody /build /out
USER nobody
WORKDIR /build
RUN --network=none tar -xzf /nugget.tar.gz --strip-components=1 \
 && mkdir -p third_party/libcester /out/bios /out/nugget/spu \
 && tar -xzf /libcester.tar.gz --strip-components=1 -C third_party/libcester
# Its plainer menu, which is C alone.
RUN --network=none make -C openbios -j"$(nproc)" \
      PREFIX=mipsel-linux-gnu FORMAT=elf32-tradlittlemips OPENBIOS_SHELL=shell \
 && cp openbios/openbios.bin /out/bios
# The tests name the cases that fail in PCSX-Redux alone: have them do it on
# the terminal anywhere.
RUN --network=none sed -i \
      -e '/if (!pcsx_present() || !pcsx_reportWrite(NULL, 0)) return NULL;/d' \
      -e 's/{ pcsx_reportWrite(str, size); }/{}/' tests/runtime/runtime.c \
 && ! grep pcsx_reportWrite tests/runtime/runtime.c
# Those that judge themselves, in a few seconds each.
RUN --network=none set -e; for test in \
      adpcm-decode capring endmute endredirect endx envx-write flag07 \
      irq-position irqrefire keyon-decode key-timing konlatch mid-block \
      mute offvoice pitch-mod pitch-write read-ahead register-width \
      reverb-address reverb-core reverb-send reverb-turns revirq \
      silent-pitch spu-off sweep-steps transfer upload-exact upload-tail \
      voice-turns volsweep \
    ; do \
        make -C tests/spu/$test PREFIX=mipsel-linux-gnu \
            FORMAT=elf32-tradlittlemips PCSX_TESTS=true; \
        cp tests/spu/$test/*.ps-exe /out/nugget/spu/$test.exe; \
    done

FROM scratch
COPY --from=build /out /
