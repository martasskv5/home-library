# syntax=docker/dockerfile:1
# Build on the host architecture and cross-compile to a static musl binary for the target
# architecture (amd64 or arm64) with cargo-zigbuild + Zig. The runtime image is debian:bookworm-slim
# to include zbar-tools for barcode decoding.
ARG RUST_VERSION=1.90
FROM --platform=$BUILDPLATFORM rust:${RUST_VERSION}-bookworm AS build

ARG TARGETARCH
ARG BUILDARCH
ARG ZIG_VERSION=0.15.2
ARG CARGO_ZIGBUILD_VERSION=0.25.1

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl xz-utils \
    && rm -rf /var/lib/apt/lists/*

# Determine Rust target and host tools for whichever architecture BuildKit is running on.
RUN case "$TARGETARCH" in \
        amd64) echo "x86_64-unknown-linux-musl" > /rust-target ;; \
        arm64) echo "aarch64-unknown-linux-musl" > /rust-target ;; \
        *) echo "Unsupported TARGETARCH: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && case "$BUILDARCH" in \
        amd64) echo "x86_64" > /host-arch; echo "x86_64-unknown-linux-gnu" > /host-triple ;; \
        arm64) echo "aarch64" > /host-arch; echo "aarch64-unknown-linux-gnu" > /host-triple ;; \
        *) echo "Unsupported BUILDARCH: $BUILDARCH" >&2; exit 1 ;; \
    esac \
    && rustup target add "$(cat /rust-target)" \
    && mkdir -p /opt/zig \
    && curl -fsSL "https://ziglang.org/download/${ZIG_VERSION}/zig-$(cat /host-arch)-linux-${ZIG_VERSION}.tar.xz" \
        | tar -xJ --strip-components=1 -C /opt/zig \
    && ln -s /opt/zig/zig /usr/local/bin/zig \
    && curl -fsSL "https://github.com/rust-cross/cargo-zigbuild/releases/download/v${CARGO_ZIGBUILD_VERSION}/cargo-zigbuild-$(cat /host-triple).tar.xz" -o /tmp/cargo-zigbuild.tar.xz \
    && tar -xJf /tmp/cargo-zigbuild.tar.xz -C /usr/local/bin --strip-components=1 \
        "cargo-zigbuild-$(cat /host-triple)/cargo-zigbuild" \
    && rm /tmp/cargo-zigbuild.tar.xz

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY web ./web

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=home-library-target,sharing=locked \
    target="$(cat /rust-target)" \
    && cargo zigbuild --locked --release --target "$target" \
    && cp "target/$target/release/home-library" /home-library \
    && mkdir -p /data \
    && chown 65534:65534 /data

# Runtime image with zbar-tools for barcode decoding
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends zbar-tools ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /home-library /home-library
COPY --from=build --chown=65534:65534 /data /data
ENV DATABASE_PATH=/data/books.db \
    PORT=8080
VOLUME ["/data"]
USER 65534:65534
EXPOSE 8080
ENTRYPOINT ["/home-library"]