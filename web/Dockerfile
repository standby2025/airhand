# syntax=docker/dockerfile:1
# Airhand 网页控制台：控制端跑在容器里，在浏览器里使用。构建上下文是仓库根目录（见 web/docker-compose.yml）。
# ── 浏览器控制台（React）──────────────────
FROM node:22-bookworm-slim AS ui
WORKDIR /web/ui
COPY web/ui/package.json web/ui/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --no-audit --no-fund
COPY web/ui/scripts/build-riv-web.mjs ./scripts/
COPY desktop/Cargo.lock /desktop/
COPY assets/icon.svg /assets/
COPY web/ui/index.html web/ui/vite.config.ts web/ui/tsconfig.json ./
COPY web/ui/public ./public
COPY web/ui/src ./src
# 解码器只用经过本次构建校验的缓存，不从宿主机源码目录复制。
RUN --mount=type=cache,target=/target/airhand-cache/web,sharing=locked npm run build

# ── 服务（Rust）──────────────────────────────────────
# web/ 有自己的锁文件；crates/airhand-paths 从根工作区继承包信息，保留完整的工作区成员布局。
FROM rust:1-slim-bookworm AS builder
WORKDIR /src/web
COPY Cargo.toml Cargo.lock /src/
COPY crates /src/crates
COPY server/Cargo.toml /src/server/
COPY server/src /src/server/src
COPY web/Cargo.toml web/Cargo.lock ./
COPY web/src ./src
# 缓存索引和已校验的压缩包，不复用上一次中断后可能只解开一半的源码目录。
RUN --mount=type=cache,target=/usr/local/cargo/registry/index \
    --mount=type=cache,target=/usr/local/cargo/registry/cache \
    --mount=type=cache,target=/src/web/target \
    cargo build --release --locked \
 && cp target/release/airhand-web /airhand-web

# ── 运行（distroless，无 shell，以 root 运行）────────────
# 挂载的 /data 可能属于宿主机用户或 Docker 创建的 root，不能假定 nonroot（65532）可写。
# 不要让组或其他用户可写该目录；使用 rootful Docker 时新文件在宿主机上属于 root。
FROM gcr.io/distroless/cc-debian12
COPY --from=builder /airhand-web /usr/local/bin/airhand-web
COPY --from=ui /web/ui/dist /usr/share/airhand/www
ENV AIRHAND_WEB_LISTEN=0.0.0.0:8080 \
    AIRHAND_WEB_ROOT=/usr/share/airhand/www \
    AIRHAND_WEB_DATA_DIR=/data \
    RUST_LOG=info
VOLUME ["/data"]
# HTTP 和 HTTPS 共用这一个端口
EXPOSE 8080/tcp
ENTRYPOINT ["/usr/local/bin/airhand-web"]
