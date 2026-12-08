# syntax=docker/dockerfile:1.7
#
# redis-wfs container image.
#
# The default (`full`) image is self-contained and rebuildable without network access:
# it carries the Rust toolchain, the complete source tree and every dependency
# vendored under /src/vendor. Inside it:
#
#     docker run --rm --network none ghcr.io/myaple/redis-wfs:latest rebuild
#
# The `slim` target holds only the binary on Debian slim.

ARG RUST_IMAGE=rust:1.91-slim-bookworm
ARG RUNTIME_IMAGE=debian:bookworm-slim

# ---- 1. vendor: the only stage that touches the network --------------------------
FROM ${RUST_IMAGE} AS vendor
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# Behind a TLS-intercepting proxy, pass its CA: --secret id=cacert,src=ca.crt
# (and the standard HTTPS_PROXY build arg).
RUN --mount=type=secret,id=cacert,required=false \
    if [ -f /run/secrets/cacert ]; then export CARGO_HTTP_CAINFO=/run/secrets/cacert; fi \
 && mkdir -p .cargo \
 && cargo vendor --locked --versioned-dirs vendor > .cargo/config.toml \
 && printf '\n[net]\noffline = true\n' >> .cargo/config.toml

# ---- 2. build: fully offline ---------------------------------------------------------
FROM ${RUST_IMAGE} AS build
WORKDIR /src
COPY . .
COPY --from=vendor /src/vendor ./vendor
COPY --from=vendor /src/.cargo ./.cargo
# No network: proves the build depends only on what is inside the image.
RUN --network=none cargo build --release --offline --locked -p wfs-server -p wfs-bench \
 && install -m 0755 target/release/redis-wfs target/release/wfs-bench /usr/local/bin/ \
 && /usr/local/bin/redis-wfs --config config/example.toml --check-config

# ---- 3. slim runtime -----------------------------------------------------------------
FROM ${RUNTIME_IMAGE} AS slim
COPY --from=build /usr/local/bin/redis-wfs /usr/local/bin/wfs-bench /usr/local/bin/
COPY config/example.toml /etc/redis-wfs/config.toml
ENV WFS_CONFIG=/etc/redis-wfs/config.toml \
    WFS_BIND=0.0.0.0:8080 \
    RUST_LOG=info
EXPOSE 8080
USER 65532:65532
HEALTHCHECK NONE
ENTRYPOINT ["/usr/local/bin/redis-wfs"]

# ---- 4. full (default): toolchain + source + vendored deps + binary ------------------
FROM ${RUST_IMAGE} AS full
LABEL org.opencontainers.image.source="https://github.com/myaple/redis-wfs" \
      org.opencontainers.image.description="Redis-backed OGC WFS 1.1/2.0 server (pure, safe Rust); includes source and vendored dependencies for offline rebuilds" \
      org.opencontainers.image.licenses="MIT"
WORKDIR /src
# Source and vendored dependencies only; build outputs are reproducible from them.
COPY . /src
COPY --from=vendor /src/vendor /src/vendor
COPY --from=vendor /src/.cargo /src/.cargo
COPY --from=build /usr/local/bin/redis-wfs /usr/local/bin/wfs-bench /usr/local/bin/
COPY scripts/container-entrypoint.sh /usr/local/bin/container-entrypoint
COPY config/example.toml /etc/redis-wfs/config.toml
ENV WFS_CONFIG=/etc/redis-wfs/config.toml \
    WFS_BIND=0.0.0.0:8080 \
    RUST_LOG=info \
    CARGO_NET_OFFLINE=true
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/container-entrypoint"]
CMD ["serve"]
