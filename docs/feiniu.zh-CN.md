# 飞牛 fnOS 应用开发规范整理与 Airhand 中转服务器封装指南

[← 返回 README](../README.zh-CN.md) · [常规部署文档](deploy.zh-CN.md)

本文分为两部分：

1. **飞牛 fnOS 应用开放平台文档核心整理**（基于官方文档 <https://developer.fnnas.com/docs/guide/>）
2. **Airhand 中转服务器（Relay）飞牛应用封装架构、打包与安装指南**

---

## 一、飞牛 fnOS 应用开发规范整理

飞牛 fnOS 应用安装包后缀为 **`.fpk`**（本质是包含 `manifest`、`config/`、`cmd/`、`wizard/`、图标以及 `app.tgz` 的归档包，正式发布时附带 `META-INF/` 签名信息）。

### 1. 应用形态选择

| 维度 | Native 原生应用 | Docker 应用 |
|---|---|---|
| 运行方式 | 直接在 fnOS 上以独立包用户运行二进制或脚本（也可依赖官方运行时 `python312`、`nodejs_v22`、`java-21-openjdk`） | 在 `config/resource` 声明 `docker-project`，由系统托管 `app/docker/docker-compose.yaml` |
| 网络依赖 | 二进制随 `.fpk` 分发，离线可直接安装启动 | 安装/首次启动依赖目标设备拉取镜像（需确保镜像支持 `linux/amd64` / `linux/arm64`） |
| 启停控制 | `cmd/main` 自行管理后台进程启停、PID 与就绪检测 | 容器启停由应用中心托管，`cmd/main` 的 `status` 通过 `docker inspect` 返回容器运行状态 |
| 适用场景 | 独立二进制服务（Rust / Go / C++）、轻量 Web 服务、系统工具 | 多容器编排（Web + DB + Cache）或重度依赖特定容器环境的项目 |

### 2. 标准工程结构与安装后目录映射

**开发期工程目录**（供 `fnpack build` 打包）：

```text
myapp/
├── manifest                 # 核心元数据配置（无扩展名，INI 键值格式）
├── ICON.PNG                 # 64×64 应用图标（PNG/JPG，sRGB，≤1024 KB，圆角矩形留白风格）
├── ICON_256.PNG             # 256×256 高清应用图标
├── app/                     # 打包进 app.tgz，安装后解压至 target（TRIM_APPDEST）
│   ├── ui/                  # 桌面入口与入口图标（manifest 声明 desktop_uidir=ui 时）
│   │   ├── config
│   │   └── images/
│   │       ├── icon_64.png
│   │       └── icon_256.png
│   └── ...                  # 业务二进制、Web 静态资源或 docker/docker-compose.yaml
├── cmd/                     # 生命周期钩子脚本
│   ├── main                 # 运行控制：start / stop / status
│   ├── install_init         # 安装文件解压前执行（此时 target 尚未解压）
│   ├── install_callback     # 安装文件解压后执行
│   ├── upgrade_init         # 升级覆盖前执行（适合备份数据库/配置）
│   ├── upgrade_callback     # 升级覆盖后执行（适合数据迁移）
│   ├── config_init          # 应用设置变更前执行
│   ├── config_callback      # 应用设置变更后执行（适合更新配置并重启服务）
│   ├── uninstall_init       # 移除已安装文件前执行
│   └── uninstall_callback   # 移除已安装文件后执行（此时 target 已移除）
├── config/
│   ├── privilege            # 运行用户与附加权限组 JSON
│   └── resource             # 系统资源集成声明 JSON（共享目录、软链、Docker 项目）
└── wizard/                  # 可选交互表单 JSON（install / upgrade / config / uninstall）
```

**安装到飞牛 fnOS 后的运行目录**（位于 `/var/apps/{appname}`，脚本中**禁止硬编码路径**，应使用环境变量）：

| 安装后软链 | 实际存储位置 | 对应环境变量 | 用途 |
|---|---|---|---|
| `target` | `/vol{n}/@appcenter/{appname}` | `TRIM_APPDEST` | 应用运行文件（由 `app/` 解压生成，升级时会被替换） |
| `etc` | `/vol{n}/@appconf/{appname}` | `TRIM_PKGETC` | 应用持久化配置文件 |
| `var` | `/vol{n}/@appdata/{appname}` | `TRIM_PKGVAR` | 应用持久化运行数据、数据库、证书、日志、PID |
| `tmp` | `/vol{n}/@apptemp/{appname}` | `TRIM_PKGTMP` | 临时文件目录 |
| `home` | `/vol{n}/@apphome/{appname}` | `TRIM_PKGHOME` | 应用专用用户的 HOME 目录 |
| `shares/` | `config/resource` 声明的共享目录 | `TRIM_DATA_SHARE_PATHS` | 暴露在飞牛文件管理器中供用户直接查看的数据目录 |

其他常用系统环境变量：

- 应用信息：`TRIM_APPNAME`、`TRIM_APPVER`、`TRIM_OLD_APPVER`（升级时）、`TRIM_APP_STATUS`
- 身份上下文：`TRIM_USERNAME`、`TRIM_GROUPNAME`、`TRIM_UID`、`TRIM_GID`
- 网络与错误反馈：`TRIM_SERVICE_PORT`、`TRIM_TEMP_LOGFILE`（**脚本失败退出前写入简明错误原因，系统会直接弹窗展示给用户**）
- 系统信息与开放 API：`TRIM_SYS_VERSION`、`TRIM_SYS_ARCH`、`TRIM_SYS_TIMEZONE`（`1.2.1200+`）、`TRIM_API_TOKEN`

### 3. `manifest` 核心字段速查

| 字段 | 说明 |
|---|---|
| `appname` | 应用唯一标识（建议全小写英文与连字符，与包名、入口前缀保持一致） |
| `version` | 版本号，如 `0.4.2` |
| `display_name` / `desc` | 应用中心显示名称与简介（`desc` 支持简洁文本或 HTML） |
| `source` | 第三方应用固定填 `thirdparty` |
| `platform` | `x86`（默认，x86_64）、`arm`（aarch64）、`all`（纯脚本或同时内置双架构产物；包体积较大时官方建议分拆 `x86` 与 `arm`） |
| `os_min_version` | 最低系统版本要求：统一网关要求 `1.1.3100+`；`service_port` 使用向导变量或多端口要求 `1.2.1200+` |
| `install_dep_apps` | 依赖应用/运行时/中间件，冒号分隔并**从右到左**安装（如 `python312`、`nodejs_v22`、`java-21-openjdk`、`redis`） |
| `desktop_uidir` / `desktop_applaunchname` | UI 配置目录（通常为 `ui`）及应用中心卡片默认打开的入口 ID |
| `service_port` / `checkport` | 服务宿主机端口（支持 `${wizard_port}` 或逗号分隔多端口）；`checkport=true` 时启动前检测端口占用 |
| `ctl_stop` | `true` 在应用中心显示启动/停止按钮；静态无后台进程应用可设 `false` |
| `disable_authorization_path` | 应用不需要用户授权访问 NAS 文件夹时设为 `true`，隐藏设置页中的“授权目录”项 |
| `changelog` | 面向用户的版本更新说明 |

### 4. `cmd/main` 退出码约定

- `start` / `stop`：成功返回 `0`，失败将可读原因写入 `$TRIM_TEMP_LOGFILE` 并返回 `1`（原生应用启动时应确认进程真正就绪，而非仅后台 `fork` 成功）。
- `status`：**正在运行返回 `0`，未运行必须返回 `3`**，异常返回 `1`。

### 5. 权限模型（`config/privilege`）与资源声明（`config/resource`）

- **最小权限原则**：上架应用严禁长期以 `root` 运行 Web 或后台监听进程，必须使用专用包用户：
  ```json
  {
    "defaults": { "run-as": "package" },
    "username": "myapp",
    "groupname": "myapp"
  }
  ```
  如需访问 GPU（如 `/dev/dri/renderD128`）等受系统组保护的设备，保持 `run-as=package` 并通过 `"join-groups": ["video", "render"]` 赋权。
- **系统资源（`config/resource`）**：按需声明 `data-share`（用户可见共享文件夹，采用 Windows ACL）、`usr-local-linker`（暴露 CLI 到 `/usr/local/bin`）或 `docker-project`。不需要额外系统资源时保留 `{}`，内部敏感数据（私钥、数据库）应放在 `TRIM_PKGVAR` 而不要放进 `data-share`。

### 6. 应用入口与统一网关（`app/ui/config`）

飞牛提供两种 Web 访问模型：

1. **独立端口入口**：配置 `protocol` + `port` + `url`，直接访问应用自身 HTTP/HTTPS 端口，不经过 NAS 登录态校验（对外服务须自带鉴权）。
2. **统一网关（推荐管理台使用）**：无需额外开放宿主机 TCP 端口，复用飞牛系统的域名与 HTTPS，由系统先校验 NAS 登录会话，再通过本地 Unix Socket（`${TRIM_APPDEST}/app.sock`）转发 HTTP / WebSocket 请求，并注入可信身份 Header：
   - `X-Trim-Userid`：当前登录用户 UID
   - `X-Trim-Username`：当前登录用户名
   - `X-Trim-Isadmin`：是否为管理员（`true` / `false`）
   - 若入口仅允许管理员查看和使用，同时配置 `"allUsers": false` 与 `"control": { "accessPerm": "readonly" }`。

### 7. 用户向导（`wizard/`）

支持 `install`、`config`（安装后在应用中心“设置”随时修改）、`upgrade`、`uninstall` 四类 JSON 表单数组。支持 `text`、`password`、`radio`、`checkbox`、`select`、`switch`、`tips` 字段类型及 `required`/`min`/`max`/`len`/`pattern` 校验规则。字段名建议使用 `wizard_` 前缀（严禁使用系统保留的 `TRIM_` 前缀），提交后会作为同名环境变量注入生命周期脚本。

### 8. 工具链、签名与上架流程

- **`fnpack`**（开发机打包 CLI）：
  - 创建骨架：`fnpack create <appname> [--template docker] [--without-ui]`
  - 本地调试打包：`fnpack build --nosign`（手动安装时系统会提示“未经验证应用”，仅限本地测试）
  - 正式签名打包：
    1. 本地生成私钥与 CSR：`openssl req -new -newkey rsa:2048 -nodes -keyout developer.key -out developer.csr -subj "/CN=fnOS Development/O=fnOS/OU=P1"`（私钥妥善保管，切勿入库或打进 `.fpk`）
    2. 在飞牛开发者中心上传 `developer.csr` 签发下载 `developer.crt`
    3. 导入并检查：`fnpack cert import -key ./developer.key -crt ./developer.crt && fnpack cert status`
    4. 签名构建：`fnpack build`（自动生成 `META-INF/signature.json`、`checksums.json`、`developer.crt`）
- **`appcenter-cli`**（飞牛设备端调试 CLI）：
  - 安装测试包：`appcenter-cli install-fpk myapp.fpk [--env config.env]`
  - 目录直装调试：`appcenter-cli install-local`
  - 启停与列表：`appcenter-cli list` / `start <appname>` / `stop <appname>`
- **开放 API（按需接入）**：前端通过 JS SDK（需 `manifest` 声明 `micro_app=true`），后端通过 Unix Socket `/var/run/trim_open_gateway_apiscope.socket` 调用 `POST /api/v1/trimapp` 并携带环境变量中的 `Authorization: Bearer $TRIM_API_TOKEN`（禁止持久化或向前端暴露 Token）。

---

## 二、Airhand 飞牛应用封装（网页控制台主服务 + 可选本机中继开关）

仓库中的 [`feiniu/`](../feiniu) 目录将 Airhand 网页控制台（[`web/`](../web)，即 `airhand-web`）与中转服务器（[`server/`](../server)，即 `airhand-server`）一体化封装为符合飞牛 fnOS 规范的原生应用 **`cloud.skyp.airhand`**（展示名 **Airhand**）。

### 1. 封装设计要点

- **网页控制台为主服务（客户端）**：从飞牛桌面打开 **Airhand** 即进入完整的 Airhand 远程桌面网页控制台（与桌面版同一套 React 界面：多标签会话、多屏总览、远程终端、声音与剪贴板同步）。
- **HTTP / HTTPS 同端口双协议直连（默认 TCP `4433`）**：
  - 网页控制台默认监听 **TCP `4433`**（同一个 TCP 端口同时支持 `http://` 与 `https://`，与本机 QUIC 中继使用的 **UDP `4433`** 协议独立、互不冲突），飞牛桌面点击图标默认直接打开 `http://<飞牛IP>:4433/`（同时保留本地 Unix Socket `${TRIM_APPDEST}/app.sock`）。
  - 无论通过局域网 HTTP（如 `http://192.168.x.x:4433`）还是 HTTPS 访问，均可直接在浏览器内使用硬件加速视频解码（HTTPS 下优先使用 WebCodecs，HTTP 下自动无缝切换至低延迟 fMP4 MSE 硬件解码管线）、远程音频与剪贴板，无需手动信任自签名证书或强制跳转 HTTPS。
- **「设置 → 服务器」内置本机中继（默认开启）**：
  - 安装启动后**默认自动开启本机中继服务**（`airhand-server`，默认 UDP `4433`），并自动同步本机中继证书 SHA-256 指纹让网页控制台开箱即在线；
  - 支持在网页控制台「设置 → 服务器」中随时开关本机中继，或修改要连接的外部中转服务器地址与证书指纹并热重连生效；
  - 支持在「本机中继」区块内直接配置 **外部域名 / IP**（如公网域名、DDNS 或局域网 IP）与 **UDP 监听端口**，并一键复制 **外部连接地址** 和 **中继证书指纹** 供其它电脑和手机客户端填入。
  - `airhand-web` 同时支持通过命令行启动参数（如 `--airhand-web-password` / `--password`、`--listen`、`--enable-local-relay` / `--local-relay`）与飞牛安装/设置向导的 `AIRHAND_WEB_PASSWORD` 配置访问密码。
- **零外部运行时依赖 & 安全隔离**：完全使用静态/便携编译的 Rust 二进制（`glibc 2.31` 兼容），不依赖 Docker 镜像拉取或 Python/Node 运行时，以飞牛专用包用户（`run-as=package`）非 root 运行。
- **升级自动备份与卸载数据保留**：升级前（`cmd/upgrade_init`）自动备份网页控制台身份密钥（`controller-key.txt`）与本机中继证书及固定控制码数据库（`airhand.db`）；卸载向导（`wizard/uninstall`）默认保留数据，也可选择彻底清除。

### 2. 目录结构

```text
feiniu/
├── build-fpk.sh                  # 一键跨架构构建并签名 .fpk 脚本
└── cloud.skyp.airhand/
    ├── manifest                  # 应用元数据（appname=cloud.skyp.airhand, os_min_version=1.2.1200）
    ├── ICON.PNG                  # 64×64 应用图标
    ├── ICON_256.PNG              # 256×256 应用图标
    ├── LICENSE                   # MIT 许可证
    ├── app/
    │   ├── bin/                  # 打包时注入 airhand-web 与 airhand-server 可执行文件
    │   ├── ui/
    │   │   ├── config            # 飞牛桌面入口与统一网关配置
    │   │   └── images/           # 桌面入口图标（64 / 256）
    │   └── www/                  # 打包时注入 client/dist 网页控制台前端资源
    ├── cmd/                      # 完整生命周期脚本（main / install / upgrade / config / uninstall）
    ├── config/
    │   ├── privilege             # run-as=package
    │   └── resource              # {}
    └── wizard/
        ├── install               # 安装参数向导（独立 HTTPS 端口、可选访问密码、控制端名称）
        ├── config                # 运行期设置向导
        └── uninstall             # 卸载数据保留/清理向导
```

### 3. 构建 `.fpk` 安装包

在仓库根目录运行 [`./feiniu/build-fpk.sh`](../feiniu/build-fpk.sh)。脚本会自动完成以下工作：

1. 若本机未安装 `fnpack`，自动下载并缓存飞牛官方 `fnpack` 工具至 `feiniu/.cache/`；
2. 优先使用本地已编译的 `target/release/airhand-server` 或调用本机 `cargo build --release -p airhand-server`；若未安装 Rust 工具链或跨架构打包，则自动从 GitHub Releases 下载对应版本的预编译包并校验 `SHA256SUMS.txt`；
3. 生成 `.fpk` 至 `feiniu/dist/`。

常用打包命令：

```bash
# 1. 构建 x86_64 飞牛设备调试包（最常见 NAS 架构）
./feiniu/build-fpk.sh --arch x86

# 2. 构建 ARM64 飞牛设备调试包
./feiniu/build-fpk.sh --arch arm

# 3. 构建同时内置 x86_64 + ARM64 的通用包（platform=all）
./feiniu/build-fpk.sh --arch all

# 4. 强制从当前仓库源码使用 cargo 编译后打包
./feiniu/build-fpk.sh --from-cargo

# 5. 使用飞牛开发者证书正式签名打包（用于提交飞牛应用中心上架）
fnpack cert import -key /path/to/developer.key -crt /path/to/developer.crt
./feiniu/build-fpk.sh --arch x86 --sign
./feiniu/build-fpk.sh --arch arm --sign
```

构建产物位于：

- `feiniu/dist/cloud.skyp.airhand_<版本>_x86.fpk`
- `feiniu/dist/cloud.skyp.airhand_<版本>_arm.fpk`
- `feiniu/dist/cloud.skyp.airhand_<版本>_all.fpk`

### 4. 在飞牛 fnOS 上安装与配置客户端

#### 方式 A：通过飞牛桌面「应用中心」手动安装

1. 使用管理员账号登录飞牛 fnOS Web 桌面，打开 **应用中心** → 点击右上角 **手动安装**（齿轮/上传图标），上传对应架构的 `.fpk` 文件。
2. 在弹出的安装向导中确认 **QUIC 监听端口 (UDP)**（默认 `4433`）等参数并完成安装。
3. 若需要在外网访问，请在路由器上添加端口转发规则，将外网 **UDP 4433**（或你修改的端口）转发到飞牛 NAS 的局域网 IP（注意协议选 **UDP**）。
4. 从飞牛桌面打开 **Airhand 中转服务器** 图标，即可查看运行状态并**一键复制证书 SHA-256 指纹**与客户端配置。

#### 方式 B：通过 SSH 使用 `appcenter-cli` 命令行安装

```bash
# 使用默认向导参数直接安装
cat > relay.env << 'EOF'
wizard_port=4433
wizard_cert_names=airhand,localhost
wizard_max_sessions=4
wizard_max_file_size=50MiB
wizard_log_level=info
EOF

appcenter-cli install-fpk cloud.skyp.airhand_0.1.0_x86.fpk --env relay.env
```

#### 可选性能优化：调大飞牛宿主机 UDP 缓冲区

与 Docker 部署相同，`airhand-server` 会请求 8 MiB 的 UDP 收发缓冲区以避免高码率画面突发丢包。Linux 默认 `rmem_max` / `wmem_max` 仅约 208 KB，建议在飞牛 SSH 终端执行一次（管理面板也会自动检测并提示）：

```bash
sudo sysctl -w net.core.rmem_max=8388608 net.core.wmem_max=8388608
echo -e 'net.core.rmem_max=8388608\nnet.core.wmem_max=8388608' | sudo tee /etc/sysctl.d/90-airhand.conf
```
