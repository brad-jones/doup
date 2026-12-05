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
COPY . .
# The toolchain file asks for targets & components the proxy doesn't need, the image already has the right toolchain.
RUN rm -f rust-toolchain.toml \
  && cargo build -p doup-proxy --features server --release --locked \
  && install -D target/release/doup-proxy /out/doup-proxy

FROM scratch AS local
COPY --from=build /out/doup-proxy /doup-proxy
USER 65534:65534
EXPOSE 3128
ENTRYPOINT ["/doup-proxy"]
