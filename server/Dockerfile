# syntax=docker/dockerfile:1
# ── 构建 ──────────────────────────────────────────────
FROM rust:1-slim-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
# 根工作区的所有成员，包括 crates/airhand-paths。
COPY crates ./crates
COPY server/Cargo.toml ./server/
COPY server/src ./server/src
RUN --mount=type=cache,target=/usr/local/cargo/registry/index \
    --mount=type=cache,target=/usr/local/cargo/registry/cache \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p airhand-server \
 && cp target/release/airhand-server /airhand-server

# ── 运行（distroless，无 shell，以 root 运行）────────────
# 挂载的 /data 可能属于宿主机用户或 Docker 创建的 root，不能假定 nonroot（65532）可写。
# 不要让组或其他用户可写该目录；使用 rootful Docker 时新文件在宿主机上属于 root。
FROM gcr.io/distroless/cc-debian12
COPY --from=builder /airhand-server /usr/local/bin/airhand-server
ENV AIRHAND_RELAY_DATA_DIR=/data \
    RUST_LOG=info
VOLUME ["/data"]
EXPOSE 4433/udp
ENTRYPOINT ["/usr/local/bin/airhand-server"]
