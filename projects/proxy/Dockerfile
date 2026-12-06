# The image of doup-proxy, the sidecar run beside every container a plugin runs, see ./README.md.
#
# - `--target release`: packages prebuilt static binaries, `<arch>/doup-proxy` in the build context (CI does this).
# - the default target builds the binary from the repo first, with the repo as the build context:
#   `docker build -f projects/proxy/Dockerfile .`, see `task build:proxy:image`.

FROM scratch AS release
ARG TARGETARCH
COPY --chmod=0755 ${TARGETARCH}/doup-proxy /doup-proxy
USER 65534:65534
EXPOSE 3128
ENTRYPOINT ["/doup-proxy"]

FROM docker.io/library/rust:1.100-alpine AS build
RUN apk add --no-cache build-base
WORKDIR /src
# Unrelated edits elsewhere in the repo must not throw away the downloaded crates or compiled dependencies, so rather
# than `COPY . .` (a layer that changes whenever anything in the repo does) the source is bind mounted & the crate
# registry & target dir live in persistent BuildKit cache mounts. `rw` lets us delete the toolchain file; the writes
# are discarded with the mount. The toolchain file asks for targets & components the proxy doesn't need, the image
# already has the right toolchain.
ENV CARGO_TARGET_DIR=/cache/target
RUN --mount=type=bind,target=/src,rw \
  --mount=type=cache,id=doup-proxy-cargo-registry,target=/usr/local/cargo/registry \
  --mount=type=cache,id=doup-proxy-cargo-git,target=/usr/local/cargo/git \
  --mount=type=cache,id=doup-proxy-target,target=/cache/target \
  rm -f rust-toolchain.toml \
  && cargo build -p doup-proxy --features server --release --locked \
  && install -D /cache/target/release/doup-proxy /out/doup-proxy

FROM scratch AS local
COPY --from=build /out/doup-proxy /doup-proxy
USER 65534:65534
EXPOSE 3128
ENTRYPOINT ["/doup-proxy"]
