# hoist and all it needs to build games (`hoist bundle`), on x86-64 or ARM64:
#
#   docker build -t hoist .
#   docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/roms" hoist build "Game (USA)"
#
# Another image can take /opt/hoist as it is. It needs glibc 2.34 or newer,
# libgcc and zlib:
#
#   COPY --from=hoist /opt/hoist /opt/hoist

FROM rust:1.100.1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS bundle
RUN rustup target add wasm32-wasip1-threads
WORKDIR /src
COPY . .
RUN cargo run --release --locked -p hoist-cli -- bundle /opt/hoist
# The standard library for programs that run here, which no module uses.
RUN rm -r /opt/hoist/lib/rust/lib/rustlib/*-linux-gnu/lib

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
COPY --from=bundle /opt/hoist /opt/hoist
RUN ln -s /opt/hoist/bin/hoist /usr/local/bin/hoist
# A NES game that only loops, to know that this image can build one.
RUN mkdir /tmp/loop && cd /tmp/loop \
 && zeros() { head -c "$1" /dev/zero; } \
 && { printf 'NES\032\001\001'; zeros 10; \
      printf '\114\000\300'; zeros 16375; printf '\000\300\000\300\000\300'; \
      zeros 8192; } > loop.nes \
 && hoist build . \
 && test -s publish/loop.wasm \
 && rm -r /tmp/loop
WORKDIR /roms
ENTRYPOINT ["hoist"]
