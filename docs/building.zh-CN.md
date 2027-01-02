# 构建

[← 返回 README](../README.zh-CN.md) · [English](building.md)

客户端会把**中转服务器的地址和证书指纹**编译进去作为默认值，所以请先[部署中转服务器](deploy.zh-CN.md#中转服务器)，记下证书指纹。

## 桌面客户端

### 依赖

| 系统 | 需要 |
|---|---|
| 所有系统 | 较新的稳定版 Rust（edition 2024）、C/C++ 工具链、编译原生编解码库用的 CMake 和 Perl。x86-64 建议安装 NASM 启用汇编优化。编译 GPUI 可执行文件不需要 Node.js，也不用构建网页前端 |
| Windows | Windows 10/11、x64 MSVC 工具链和 Windows SDK。可用 Git for Windows 自带的 Perl。打包另需 Node.js（CI 用 24）、标准 NSIS 3 和 Visual Studio 中可再发行的 Visual C++ x64 运行库 DLL |
| macOS | macOS 13 及以上、带 macOS 14.2+ SDK（编译麦克风转发）的 Xcode 和 Metal 工具链（`xcrun -sdk macosx metal --version`）。发布版使用 `MACOSX_DEPLOYMENT_TARGET=13.0` |
| Linux | Debian 12+ / Ubuntu 24.04+，图形和音频开发库、GStreamer 1.22+ 和 PipeWire 0.3.49+。打包需要 `dpkg-dev` |

Debian / Ubuntu：

```bash
sudo apt install build-essential cmake perl nasm pkg-config dpkg-dev desktop-file-utils \
  libssl-dev libgtk-3-dev libglib2.0-dev libdbus-1-dev libfontconfig-dev libfreetype-dev libvulkan-dev \
  libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-xcb-dev libxcb1-dev \
  libxcb-shape0-dev libxcb-xfixes0-dev libxcb-randr0-dev libxcb-shm0-dev libxcb-composite0-dev \
  libasound2-dev libpulse-dev libpipewire-0.3-dev libsdl2-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-gl gstreamer1.0-libav
```

Wayland 被控端走桌面门户时还需要 `sudo apt install pipewire gstreamer1.0-pipewire xdg-desktop-portal`，以及与桌面匹配的门户后端（如 `xdg-desktop-portal-gnome` 或 `xdg-desktop-portal-kde`）。装了 `gstreamer1.0-tools` 后可用 `gst-inspect-1.0 pipewiresrc` 检查采集插件。X11 和原生 wlr 采集不需要这个插件。原生键盘使用 `libxkbcommon0` 和 `xkb-data`。

### 服务器地址和证书指纹

编译前设置环境变量 `AIRHAND_SERVER` 和 `AIRHAND_SERVER_FP`。被控端和控制端各自使用这组默认值：

- 不设置 `AIRHAND_SERVER` 时连接 `127.0.0.1:4433`
- 指纹的格式不对（不是 64 位十六进制，允许用 `:` 或空格分隔）时构建会直接报错
- 被控端：首次创建 `config.toml` 时启用编译时预设的服务器。之后只注册 `[[relays]]` 中 `enabled = true` 的地址，逐台检查 `fingerprint`，空列表不注册
- 控制端：新用户资料采用编译时的默认值。`profile.dat` 按用户保存中转列表、快速连接选择和信任记录。**启动时**设置这两个环境变量仅覆盖本次运行的控制端，不会修改本机共享。见[配置文件](usage.zh-CN.md#配置文件)

> [!NOTE]
> 没有固定指纹时，两端各自记住首次连接的证书，之后证书变了就拒绝连接。首次连接防不了中间人，正式发布时请固定核实过的指纹。如果服务器确实换了证书，请核实后分别更新被控端和控制端的指纹。

### 自动更新

客户端从哪个 GitHub 仓库的 Releases 检查[更新](usage.zh-CN.md#自动更新)，由构建时的环境变量 `AIRHAND_UPDATE_REPO`（`owner/repo`）决定，桌面版、Android、iOS 都一样。发布流程（`.github/workflows/release.yml`）把它设成仓库自己，所以发布的客户端从 [sqlpxc/airhand](https://github.com/sqlpxc/airhand/releases) 更新（在 fork 里运行就是 fork 自己的发布）。

不设置时不检查更新，也没有更新的选项：发布的安装包里编译进去的是发布者的中转服务器，自己部署了服务器、自己构建的客户端如果从官方发布更新，就连到别人的服务器上去了。要给自己的构建发布更新，在 fork 里运行发布流程（推一个 tag）就行；客户端按 `Airhand_<版本>_<平台>` 的文件名找安装包（见 release.yml 开头）。格式不对时桌面版、Android 的构建直接报错（iOS 当作没有设置）。Android 的更新要一直用同一个密钥签名，否则系统装不上。

#### 给桌面和 Android 启用更新加速

在仓库根目录生成一对**专用于更新清单**的 P-256 密钥（每个发布者只做一次）。以下命令把私钥写在仓库外，已有文件不会覆盖；标准输出只有公钥：

```sh
node .github/scripts/sign-update.mjs keygen ../airhand-update-private.pem
```

在 GitHub 仓库的 **Settings → Secrets and variables → Actions** 配置：

1. **Variable** `AIRHAND_UPDATE_PUBLIC_KEY`：命令输出的一行 Base64 公钥（SPKI）。桌面和 Android 构建把它编进客户端；本地构建可用同名环境变量。
2. **Secret** `AIRHAND_UPDATE_PRIVATE_KEY`：上面生成的整个 PEM 文件内容（包含首尾标记和换行），只供发布任务签名。妥善离线备份，不提交、不放进构建参数；它和 Android 的 APK 签名密钥、中转服务器证书无关。

发布流程在上传前生成 `Airhand-update.json`，用 ECDSA P-256 / SHA-256 签名 `payload` 的 UTF-8 原文（仓库、版本、预发布标记、各安装包名、大小和 SHA-256）。客户端只用 API 发现候选版本，验证清单后才提示可更新。无论是否走加速，清单缺失或验签失败都不回退到 GitHub 的摘要。

两项都不配仍可发布，但只支持直连，不显示加速选项；只配了一项或密钥不匹配会阻止发布。首次启用要先通过直连或可信渠道安装内置公钥的版本。以后每次发版都要沿用同一对密钥；更换或丢失私钥后，已发布客户端将无法验证后续更新。

### 编译和打包

以下命令在**仓库根目录**运行。桌面应用和桌面专用 crate 共用一个 Cargo 工作区和 `desktop/Cargo.lock`，统一继承 `desktop/Cargo.toml` 中的 `[workspace.package].version`。发布流程在构建前用 `.github/scripts/set-version.mjs` 在这里写入标签指定的版本号。

Windows（PowerShell）：

```powershell
$env:AIRHAND_SERVER    = "relay.example.com:4433"
$env:AIRHAND_SERVER_FP = "<服务器证书指纹>"
cargo build --locked --release --manifest-path desktop/Cargo.toml
```

macOS / Linux：

```bash
export AIRHAND_SERVER=relay.example.com:4433
export AIRHAND_SERVER_FP="<服务器证书指纹>"
# 仅 macOS：export MACOSX_DEPLOYMENT_TARGET=13.0
cargo build --locked --release --manifest-path desktop/Cargo.toml
```

Cargo 生成 `desktop/target/release/airhand.exe`（Windows）或 `desktop/target/release/airhand`（macOS / Linux）。未安装时默认使用 `--controller`，不启动被控端。显式加 `--host` 才会以当前登录用户的身份在进程内共享本机。两种模式都不会安装服务。开发时可用 `cargo run --locked --manifest-path desktop/Cargo.toml -- --controller` 编译并启动独立控制端。

**打包是单独的一步。** 用 Cargo 默认输出目录完成 release 构建后，运行对应平台的命令。脚本使用 `assets/icons/` 里的图标，安装包输出到仓库根目录的 `dist/`。验证命令见[开发 → 测试](development.zh-CN.md#测试)。

| 系统 | 打包命令 | `dist/` 下的文件 |
|---|---|---|
| Windows x64 | `node packaging/windows/build.mjs` | `Airhand_<版本>_x64-setup.exe`（发布时改名为 `Airhand_<版本>_windows-x64-setup.exe`） |
| macOS arm64 / x64 | `bash packaging/macos/build.sh` | `Airhand.app` 和 `Airhand_<版本>_macos-<架构>.dmg` |
| Linux x64 / arm64 | `bash packaging/linux/build.sh` | `Airhand_<版本>_linux-<架构>.deb` |

Windows 运行安装程序，macOS 把 `Airhand.app` 拷到“应用程序”文件夹，Linux 用 `sudo apt install "./dist/<文件名>.deb"` 安装（替换为实际文件名）。安装版默认启动托盘和被控端，Windows 为所有用户安装时使用系统服务。`--background` 用于自动启动时只进托盘、不打开主窗口。见[启动方式](usage.zh-CN.md#被控端默认)。

### RIV

Windows、macOS、Linux、Android 和 iOS 默认包含 [RIV](https://github.com/sqlpxc/riv) 并优先协商使用。无损层和会话协议使用原生 Rust，不需要额外编译参数或 Wasm 工具链。Windows x64 还包含 `riv-gpu`，可用 NVIDIA D3D11 / NVENC 加速。移动端通过 `airhand-mobile` 共用收发实现，由 JNI 和 C ABI 连接系统编解码器。

独立的网页控制台在 `npm run dev`、`npm run build`、`npm test` 和 Docker 构建时准备仓库根目录下的 `target/airhand-cache/web/riv_web.wasm`。构建时核对 `desktop/Cargo.lock` 中的 RIV 修订，下载对应的 GitHub 发布包，分别校验压缩包和解码器的 SHA-256。浏览器从网页控制台加载解码器，不访问 GitHub。用 Node.js 22.18+ 在 `web/ui/` 执行 `npm ci` 安装依赖后，可在离线开发前运行 `npm run riv:web` 预先缓存。

升级 RIV 时，同步更新 `desktop/Cargo.toml` 与 `crates/airhand-mobile/Cargo.toml` 的 Git 标签，刷新根目录、`desktop/`、`android/native/`、`ios/native/` 的 `Cargo.lock`，以及 `web/ui/scripts/build-riv-web.mjs` 里的版本、提交和校验值。

要与本地 RIV 联调，把两仓库放在同一父目录，在仓库根目录的 `.cargo/config.toml` 中临时添加以下覆盖（不要提交）：

```toml
[patch."https://github.com/sqlpxc/riv"]
riv-hybrid = { path = "../riv/hybrid" }
riv-gpu = { path = "../riv/gpu" }
```

在仓库根目录执行 `cargo check --manifest-path desktop/Cargo.toml --workspace` 更新 `desktop/Cargo.lock`。使用本地覆盖时，网页构建和前端测试改从本地源码编译 `riv-web`，需先执行 `rustup target add wasm32-unknown-unknown`。提交或构建 Docker 镜像前，移除覆盖并再执行上述 Cargo 命令，确认锁文件恢复为 Git 版本。

在仓库根目录用 `cargo test --locked --manifest-path desktop/Cargo.toml -p airhand-player --lib riv` 测原生播放，`cargo test --locked --manifest-path desktop/Cargo.toml -p airhand-host --lib riv` 测编码。浏览器解码在 `web/ui/` 下用 `npm test` 另测。支持 AV1、HEVC 和 H.264 NVENC 的 Windows x64 机器可单独跑硬件测试：`cargo test --locked --manifest-path desktop/Cargo.toml -p airhand-host --lib runtime::encoder::riv::gpu::tests -- --ignored --test-threads=1`。双显卡电脑以采集显示器所在的显卡为准。

### Windows 说明

- `packaging/windows/` 的 [Windows 安装程序](usage.zh-CN.md#windows-安装版)支持为所有用户安装（系统服务）或仅为当前用户安装（进程内被控端）。打包本身不会执行安装
- `build.mjs` 按 `payload.txt` 准备文件，将 Visual C++ 运行库 DLL 放在 `airhand.exe` 旁。找不到时可将 `AIRHAND_CRT_DIR` 指向 x64 的 `Microsoft.VC*.CRT` 目录，或将 `MAKENSIS` 指向 `makensis.exe`。单独运行 Cargo 生成的程序需要本机有兼容的运行库
- 打包不再下载或包含 VDD、usbip-win2 和 ConPTY。它们在[设置 → 组件](usage.zh-CN.md#本机组件)按需从 GitHub 获取，不需要设置 `AIRHAND_UPDATE_REPO`。发布文件选择与校验见 `desktop/updater/src/runtime/components.rs`。

### macOS 说明

- 不带参数时打包本机架构的构建。如果 Cargo 用了 `--target`，请传入相同的目标三元组，例如 `bash packaging/macos/build.sh x86_64-apple-darwin`。再次打包前请先移走已有的 `dist/Airhand.app`
- `packaging/macos/Info.plist` 和 `packaging/macos/Entitlements.plist` 提供应用信息和 Hardened Runtime 权限（包括麦克风访问）。脚本做临时签名并验证应用和磁盘映像，**没有**使用 Developer ID 签名或 Apple 公证。macOS 可能阻止下载的应用运行，升级后也可能需要重新授权

### Linux 说明

在目标架构（`amd64` 或 `arm64`）上编译和打包。`packaging/linux/build.sh` 检查 ELF 架构，用 `dpkg-shlibdeps` 解析链接库依赖，并按 `packaging/linux/control` 添加运行时插件和工具。安装包提供 `/usr/bin/airhand`、应用启动项和图标。请在有 Vulkan 驱动的图形桌面中运行。托盘通过 D-Bus 使用 StatusNotifierItem，剪贴板传文件需要 FUSE 3。

## Android（APK）

需要：JDK 17 及以上（Android Studio 自带的就行）、Android SDK（Platform 36.1）和 NDK 27、Rust 的 Android 目标、[cargo-ndk](https://github.com/bbqsrc/cargo-ndk)：

```bash
# Android SDK 里的 sdkmanager（或者在 Android Studio 的 SDK Manager 里勾选）
sdkmanager "platforms;android-36.1" "build-tools;36.0.0" "ndk;27.2.12479018"
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
cargo install cargo-ndk
```

在 `android/` 里构建。Gradle 用 cargo-ndk 一起编译 `android/native` 里的 JNI 包装和共用的 `airhand-mobile`、`airhand-terminal`，无需安装桌面客户端的依赖。服务器地址和指纹和桌面版一样是编译进去的默认值，装好后可以在应用的“设置”里改。

Windows（PowerShell）：

```powershell
cd android
# 告诉 Gradle Android SDK 在哪里（或者设置环境变量 ANDROID_HOME）
"sdk.dir=C\:/Users/<你>/AppData/Local/Android/Sdk" | Out-File -Encoding ascii local.properties
$env:AIRHAND_SERVER    = "relay.example.com:4433"
$env:AIRHAND_SERVER_FP = "<服务器证书指纹>"
./gradlew assembleRelease
```

macOS / Linux：

```bash
cd android
export ANDROID_HOME=~/Library/Android/sdk   # Linux 上一般是 ~/Android/Sdk
export AIRHAND_SERVER=relay.example.com:4433
export AIRHAND_SERVER_FP="<服务器证书指纹>"
./gradlew assembleRelease
```

生成 `android/app/build/outputs/apk/release/Airhand-<版本>-release.apk`（约 12 MB，含 arm64-v8a / armeabi-v7a / x86_64）。

- 一个 APK 同时支持手机和电视（Android 7.0 及以上）；只要某一种 CPU 时用 `-Pairhand.abis=arm64-v8a` 可以编得更快、更小
- **签名**：设置了 `AIRHAND_KEYSTORE`（以及 `AIRHAND_KEYSTORE_PASSWORD`、`AIRHAND_KEY_ALIAS`、`AIRHAND_KEY_PASSWORD`）就用你的密钥签名；没设置时用本机的调试密钥签名，生成的 APK 也能直接安装。要发给别人长期使用（覆盖安装升级），请始终用同一个自己的密钥
- `./gradlew assembleDebug` 生成调试版（包名 `app.airhand.android.debug`，可以和正式版同时安装）
- 指纹写错了构建会直接报错（规则和桌面版相同）
