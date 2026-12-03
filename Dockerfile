# syntax=docker/dockerfile:1.7
# Build from the parent directory: docker build -f privchat/Dockerfile -t privchat:local .
ARG RUST_VERSION=1.100.1
FROM rust:${RUST_VERSION}-bookworm AS builder
WORKDIR /workspace/projects

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential cmake pkg-config git ca-certificates libssl-dev \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse \
    CARGO_NET_GIT_FETCH_WITH_CLI=true \
    CARGO_HTTP_MULTIPLEXING=false \
    CARGO_HTTP_TIMEOUT=600 \
    CARGO_NET_RETRY=5
RUN git config --global http.version HTTP/1.1

# The protocol build script requires this exact flatc version. Build it on Linux.
ARG FLATBUFFERS_REF=v25.12.19-2026-02-06-03fffb2
RUN git clone --depth 1 --branch "${FLATBUFFERS_REF}" \
      https://github.com/google/flatbuffers.git /tmp/flatbuffers \
    && cmake -S /tmp/flatbuffers -B /tmp/flatbuffers-build \
      -DFLATBUFFERS_BUILD_TESTS=OFF -DCMAKE_BUILD_TYPE=Release \
    && cmake --build /tmp/flatbuffers-build --target flatc --parallel 2 \
    && install -m 755 /tmp/flatbuffers-build/flatc /usr/local/bin/flatc \
    && flatc --version | grep -Fx 'flatc version 25.12.19' \
    && rm -rf /tmp/flatbuffers /tmp/flatbuffers-build

COPY msgtrans ./msgtrans
COPY privchat-protocol ./privchat-protocol
COPY privchat ./privchat
WORKDIR /workspace/projects/privchat

# SQLx reads checked-in query metadata. No database, credentials or migrations
# are used during image construction. Missing metadata fails the build.
ENV SQLX_OFFLINE=true
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    set -eu; \
    if [ ! -f Cargo.lock ]; then \
      echo 'ERROR: Cargo.lock is missing. Upload privchat/Cargo.lock with the source.' >&2; exit 1; \
    fi; \
    if [ ! -d .sqlx ]; then \
      echo 'ERROR: .sqlx is missing. Upload the entire privchat/.sqlx hidden directory.' >&2; exit 1; \
    fi; \
    set -- .sqlx/query-*.json; \
    if [ ! -f "$1" ]; then \
      echo 'ERROR: .sqlx contains no query metadata. Upload its query-*.json files.' >&2; exit 1; \
    fi; \
    cargo build --locked --release --bin privchat

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates libgcc-s1 libssl3 tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 privchat \
    && useradd --system --uid 10001 --gid privchat --no-create-home privchat \
    && mkdir -p /etc/privchat /var/lib/privchat/storage /var/log/privchat \
    && chown -R privchat:privchat /var/lib/privchat /var/log/privchat
WORKDIR /var/lib/privchat
COPY --from=builder /workspace/projects/privchat/target/release/privchat /usr/local/bin/privchat
COPY --from=builder /workspace/projects/privchat/config.example.toml /etc/privchat/config.toml
ENV TZ=Asia/Shanghai
EXPOSE 9001/tcp 9001/udp 9080/tcp 9083/tcp
USER 10001:10001
ENTRYPOINT ["privchat"]
CMD ["--config-file", "/etc/privchat/config.toml"]

