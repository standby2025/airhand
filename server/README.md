# Airhand relay · 中转服务器

**Docker Compose** (repository root, UDP 4433) · **Docker Compose**（仓库根目录，UDP 4433）：

```bash
docker compose up -d
docker compose logs airhand | grep fingerprint
```

**Build and test from source** (repository root) · **源码构建与测试**（仓库根目录）：

```sh
cargo build --locked --release -p airhand-server
cargo test --locked -p airhand-server
```

- **Upgrade:** keep `data/` next to the Compose file or standalone binary. Run `docker compose pull && docker compose up -d`, or stop the standalone relay, replace its binary and restart. Back up the certificate, private key and control-code database together.
- **Development:** `cargo run --locked -p airhand-server` uses `data/relay/` in this checkout. For custom paths, see [Deployment](../docs/deploy.md#relay-server).

---

- **升级**：保留 Compose 文件或独立程序旁的 `data/`。Docker 执行 `docker compose pull && docker compose up -d`；独立部署停服、替换程序后重启。证书、私钥和控制码数据库请一起备份。
- **开发**：在仓库内运行 `cargo run --locked -p airhand-server`，默认使用 `data/relay/`。自定义路径见[部署](../docs/deploy.zh-CN.md#中转服务器)。
