# videocalls-node — the server side of the network: bootstrap node, DHT server and relay.
# Build from the repository root (or let docker compose do it):
#   docker build -f deploy/node.Dockerfile -t videocalls-node .
# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS build
WORKDIR /src

# The workspace lists the desktop crate as a member. Cargo wants its manifest and the files of
# its targets to exist, even though the crate is not compiled here: empty placeholders satisfy it.
COPY Cargo.toml Cargo.lock ./
COPY src-tauri/Cargo.toml src-tauri/
RUN mkdir -p src-tauri/src \
    && touch src-tauri/src/lib.rs src-tauri/src/main.rs src-tauri/build.rs
COPY src ./src

# `corp_ca` is an optional build secret: the CA certificate of a TLS-inspecting proxy between
# this machine and crates.io. Only needed when builds run behind such a proxy.
#   docker build --secret id=corp_ca,src=/path/to/corporate-ca.pem ...
# The caches keep compiled dependencies between builds while the sources change.
RUN --mount=type=secret,id=corp_ca,required=false,target=/run/corp-ca.pem \
    --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    set -eu; \
    if [ -s /run/corp-ca.pem ]; then export CARGO_HTTP_CAINFO=/run/corp-ca.pem; fi; \
    cargo build --locked --release --bin videocalls-node \
    && cp target/release/videocalls-node /usr/local/bin/videocalls-node

FROM debian:bookworm-slim
# The node runs as an unprivileged user; /data holds its identity and the DHT records.
RUN mkdir -p /data && chown 1000:1000 /data
COPY --from=build /usr/local/bin/videocalls-node /usr/local/bin/videocalls-node
ENV NODE_DATA_DIR=/data
USER 1000:1000
EXPOSE 8443/tcp 8443/udp
CMD ["videocalls-node"]
