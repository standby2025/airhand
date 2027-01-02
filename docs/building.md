# Building

[← Back to README](../README.md) · [简体中文](building.zh-CN.md)

The clients have the **relay server's address and certificate fingerprint** compiled in as defaults, so [deploy the relay server](deploy.md#relay-server) first and note its certificate fingerprint.

## Desktop client

### Requirements

| System | Needs |
|---|---|
| All | Recent stable Rust (edition 2024), C/C++ toolchain, CMake and Perl for native codecs. Install NASM on x86-64 for assembly optimizations. Building the GPUI executable does not require Node.js or a web frontend build |
| Windows | Windows 10/11, x64 MSVC toolchain and Windows SDK. Perl from Git for Windows works. Packaging also needs Node.js (CI uses 24), stock NSIS 3 and the Visual C++ x64 redistributable DLLs from Visual Studio |
| macOS | macOS 13+, Xcode with a macOS 14.2+ SDK for microphone forwarding, and the Metal toolchain (`xcrun -sdk macosx metal --version`). Use `MACOSX_DEPLOYMENT_TARGET=13.0` for the release target |
| Linux | Debian 12+ / Ubuntu 24.04+, graphics and audio development libraries, GStreamer 1.22+ and PipeWire 0.3.49+. Packaging needs `dpkg-dev` |

Debian / Ubuntu:

```bash
sudo apt install build-essential cmake perl nasm pkg-config dpkg-dev desktop-file-utils \
  libssl-dev libgtk-3-dev libglib2.0-dev libdbus-1-dev libfontconfig-dev libfreetype-dev libvulkan-dev \
  libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-xcb-dev libxcb1-dev \
  libxcb-shape0-dev libxcb-xfixes0-dev libxcb-randr0-dev libxcb-shm0-dev libxcb-composite0-dev \
  libasound2-dev libpulse-dev libpipewire-0.3-dev libsdl2-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-gl gstreamer1.0-libav
```

Wayland hosts using the desktop portal also need `sudo apt install pipewire gstreamer1.0-pipewire xdg-desktop-portal` at runtime, plus the portal backend for your desktop (e.g. `xdg-desktop-portal-gnome` or `xdg-desktop-portal-kde`). Check `gst-inspect-1.0 pipewiresrc` with `gstreamer1.0-tools` installed. X11 and native wlr capture do not need this plugin. Native keyboard input uses `libxkbcommon0` and `xkb-data`.

### Server address and certificate fingerprint

Set `AIRHAND_SERVER` and `AIRHAND_SERVER_FP` before compiling. The host and controller use these defaults independently:

- Without `AIRHAND_SERVER` the client connects to `127.0.0.1:4433`
- A malformed fingerprint (it must be 64 hex digits; `:` and spaces are allowed) fails the build
- Host: a fresh `config.toml` enables the build-time relay. After that, the host registers only `[[relays]]` entries with `enabled = true`, checking each `fingerprint` independently. An empty list means no registration
- Controller: new profiles use the build defaults. `profile.dat` stores the relay list, Quick connect selection and trust history per user. Setting the environment variables **at launch** overrides controller settings for that run only, never host registration. See [configuration](usage.md#configuration-file)

> [!NOTE]
> Without a pin, each side remembers the first certificate it sees and refuses a different one later. That first connection is vulnerable to interception. Pin the verified fingerprint for releases. After an intentional certificate change, verify and update the pin separately for the host and controller.

### Updates

Which GitHub repository's Releases a client checks for [updates](usage.md#updates) is set at build time with the `AIRHAND_UPDATE_REPO` environment variable (`owner/repo`), the same for desktop, Android and iOS. The release workflow (`.github/workflows/release.yml`) sets it to the repository itself, so released clients update from [sqlpxc/airhand](https://github.com/sqlpxc/airhand/releases) (a fork's own releases when run in a fork).

Without it the client doesn't check for updates and has no update options: released packages have the publisher's relay server compiled in, so a client you built for your own server would end up connected to someone else's server after updating from the official releases. To publish updates for your own builds, run the release workflow in your fork (push a tag); clients look for `Airhand_<version>_<platform>` files (see the top of release.yml). A malformed value fails desktop and Android builds (iOS treats it as unset). Android updates must always be signed with the same key, or the system refuses to install them.

#### Enabling update proxies on desktop and Android

Generate a **dedicated update signing key** once per publisher from the repository root. This writes the private key outside the repository without overwriting an existing file and prints only the public key:

```sh
node .github/scripts/sign-update.mjs keygen ../airhand-update-private.pem
```

In the GitHub repository under **Settings → Secrets and variables → Actions**, set:

1. **Variable** `AIRHAND_UPDATE_PUBLIC_KEY` to the single line of Base64 SPKI printed by the command. Desktop and Android embed it at build time. Local builds can use the environment variable of the same name.
2. **Secret** `AIRHAND_UPDATE_PRIVATE_KEY` to the complete PEM file contents, including the delimiters and line breaks. Only the publishing step needs it. Keep a secure offline backup; never commit it or pass it to client builds. This key is separate from the APK signing key and relay certificate.

Before uploading, the workflow generates `Airhand-update.json` and signs the UTF-8 bytes of `payload` (repository, version, pre-release flag, installer names, sizes and SHA-256 hashes) using ECDSA P-256 / SHA-256. Clients use the API for discovery only and verify the manifest before offering an update. Even a direct connection never falls back to GitHub digests if the manifest is missing or invalid.

Leaving both unset keeps direct-only updates with no proxy setting. A missing half or mismatched keys block publication. Bootstrap by installing a build with the public key directly or through a trusted channel. Keep the same pair for every release: replacing or losing the private key prevents installed clients from verifying future updates.

### Build

Run from the **repository root**. The app and its private crates share one Cargo workspace and `desktop/Cargo.lock`. They inherit the desktop release version from `[workspace.package].version` in `desktop/Cargo.toml`; the release workflow applies the tag there using `.github/scripts/set-version.mjs` before building.

Windows (PowerShell):

```powershell
$env:AIRHAND_SERVER    = "relay.example.com:4433"
$env:AIRHAND_SERVER_FP = "<server certificate fingerprint>"
cargo build --locked --release --manifest-path desktop/Cargo.toml
```

macOS / Linux:

```bash
export AIRHAND_SERVER=relay.example.com:4433
export AIRHAND_SERVER_FP="<server certificate fingerprint>"
# macOS only: export MACOSX_DEPLOYMENT_TARGET=13.0
cargo build --locked --release --manifest-path desktop/Cargo.toml
```

Cargo produces `desktop/target/release/airhand.exe` (Windows) or `desktop/target/release/airhand` (macOS / Linux). An uninstalled build defaults to `--controller`, with no host. For in-process sharing as the signed-in user, explicitly use `--host`. Neither mode installs a service. For development, `cargo run --locked --manifest-path desktop/Cargo.toml -- --controller` builds and starts the standalone controller.

**Packaging is a separate step.** Run the command for your OS after the release build, using Cargo's default target directory. The scripts use the icons in `assets/icons/` and put packages in `dist/` at the repository root. See [Development → Tests](development.md#tests) for verification commands.

| System | Package command | Output in `dist/` |
|---|---|---|
| Windows x64 | `node packaging/windows/build.mjs` | `Airhand_<version>_x64-setup.exe` (published as `Airhand_<version>_windows-x64-setup.exe`) |
| macOS arm64 / x64 | `bash packaging/macos/build.sh` | `Airhand.app` and `Airhand_<version>_macos-<arch>.dmg` |
| Linux x64 / arm64 | `bash packaging/linux/build.sh` | `Airhand_<version>_linux-<arch>.deb` |

Use the installer on Windows, copy `Airhand.app` to Applications on macOS, or install the local Debian package with `sudo apt install "./dist/<filename>.deb"` (replace the filename). The installed app normally runs the tray and host, using the service for all-users Windows installations. `--background` is for autostart without opening the main window. See [launch modes](usage.md#host-default).

### RIV

Windows, macOS, Linux, Android and iOS include and prefer [RIV](https://github.com/sqlpxc/riv) by default. Native Rust handles the lossless layer and session protocol. No extra build flags or Wasm target are needed. Windows x64 includes `riv-gpu` for NVIDIA D3D11/NVENC acceleration. Mobile builds share the sender and receiver in `airhand-mobile` and use JNI or the C ABI to integrate platform codecs.

For the separate web console, `npm run dev`, `npm run build`, `npm test` and the Docker build prepare `target/airhand-cache/web/riv_web.wasm` at the repository root. The build checks the RIV revision in `desktop/Cargo.lock` and verifies the SHA-256 of both the GitHub release archive and the decoder. The browser loads it from the web console, not GitHub. With Node.js 22.18+ and dependencies installed (`npm ci`), run `npm run riv:web` in `web/ui/` to populate the local cache before working offline.

When upgrading RIV, update the Git tags in `desktop/Cargo.toml` and `crates/airhand-mobile/Cargo.toml`, refresh `Cargo.lock` at the root and in `desktop/`, `android/native/` and `ios/native/`, and update the release pins in `web/ui/scripts/build-riv-web.mjs` together.

For local development, put both repositories side by side and add a temporary override to the repository root `.cargo/config.toml` (do not commit the override):

```toml
[patch."https://github.com/sqlpxc/riv"]
riv-hybrid = { path = "../riv/hybrid" }
riv-gpu = { path = "../riv/gpu" }
```

Run `cargo check --manifest-path desktop/Cargo.toml --workspace` from the root to refresh `desktop/Cargo.lock`. With a local override, web builds and tests compile `riv-web` from that checkout instead of downloading it, so first run `rustup target add wasm32-unknown-unknown`. Remove the override and repeat the Cargo check to restore the Git revisions before committing or building a Docker image.

From the root, run `cargo test --locked --manifest-path desktop/Cargo.toml -p airhand-player --lib riv` for native playback and `cargo test --locked --manifest-path desktop/Cargo.toml -p airhand-host --lib riv` for encoding. Test browser decoding with `npm test` in `web/ui/`. On Windows x64 with AV1, HEVC and H.264 NVENC, the optional GPU tests are `cargo test --locked --manifest-path desktop/Cargo.toml -p airhand-host --lib runtime::encoder::riv::gpu::tests -- --ignored --test-threads=1`. Acceleration depends on the adapter capturing the display.

### Windows notes

- The [Windows installer](usage.md#windows-installation) in `packaging/windows/` supports all users (system service) or just the current user (in-process host). Building the installer does not install it
- `build.mjs` stages the files in `payload.txt`, including the Visual C++ runtime DLLs beside `airhand.exe`. Set `AIRHAND_CRT_DIR` to the x64 `Microsoft.VC*.CRT` directory or `MAKENSIS` to `makensis.exe` if discovery fails. A bare Cargo build needs a compatible runtime on the machine
- Packaging no longer fetches or bundles VDD, usbip-win2 or ConPTY. [Settings → Components](usage.md#local-components) fetches them on demand from GitHub, independently of `AIRHAND_UPDATE_REPO`. See `desktop/updater/src/runtime/components.rs` for release selection and verification.

### macOS notes

- Without an argument the script packages the local build. If you used Cargo's `--target`, pass the same triple, e.g. `bash packaging/macos/build.sh x86_64-apple-darwin`. Move any previous `dist/Airhand.app` aside before packaging again
- `packaging/macos/Info.plist` and `packaging/macos/Entitlements.plist` supply bundle metadata and Hardened Runtime permissions, including microphone access. The script signs ad hoc and verifies the app and disk image. This is **not** Developer ID signing or notarization. macOS may block downloaded builds or require permissions again after an upgrade

### Linux notes

Build and package on the target architecture (`amd64` or `arm64`). `packaging/linux/build.sh` checks the ELF architecture, resolves linked library dependencies with `dpkg-shlibdeps`, and adds runtime plugins and helpers from `packaging/linux/control`. The package installs `/usr/bin/airhand`, the application launcher and icons. Use a graphical login session with a Vulkan driver. The tray uses StatusNotifierItem over D-Bus. File clipboard transfers require FUSE 3.

## Android (APK)

Requirements: JDK 17 or later (the one bundled with Android Studio works), the Android SDK (platform 36.1) and NDK 27, Rust's Android targets and [cargo-ndk](https://github.com/bbqsrc/cargo-ndk):

```bash
# sdkmanager from the Android SDK (or tick them in Android Studio's SDK Manager)
sdkmanager "platforms;android-36.1" "build-tools;36.0.0" "ndk;27.2.12479018"
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
cargo install cargo-ndk
```

Build in `android/`. Gradle uses cargo-ndk to build the JNI wrapper in `android/native` with the shared `airhand-mobile` and `airhand-terminal` crates. No desktop client dependencies are needed. As on the desktop, the server address and fingerprint are compiled-in defaults that can be changed later in the app's Settings.

Windows (PowerShell):

```powershell
cd android
# tell Gradle where the Android SDK is (or set ANDROID_HOME)
"sdk.dir=C\:/Users/<you>/AppData/Local/Android/Sdk" | Out-File -Encoding ascii local.properties
$env:AIRHAND_SERVER    = "relay.example.com:4433"
$env:AIRHAND_SERVER_FP = "<server certificate fingerprint>"
./gradlew assembleRelease
```

macOS / Linux:

```bash
cd android
export ANDROID_HOME=~/Library/Android/sdk   # usually ~/Android/Sdk on Linux
export AIRHAND_SERVER=relay.example.com:4433
export AIRHAND_SERVER_FP="<server certificate fingerprint>"
./gradlew assembleRelease
```

This produces `android/app/build/outputs/apk/release/Airhand-<version>-release.apk` (~12 MB, arm64-v8a / armeabi-v7a / x86_64).

- One APK for phones and TVs (Android 7.0 or later); `-Pairhand.abis=arm64-v8a` builds just one CPU type, faster and smaller
- **Signing**: with `AIRHAND_KEYSTORE` (plus `AIRHAND_KEYSTORE_PASSWORD`, `AIRHAND_KEY_ALIAS`, `AIRHAND_KEY_PASSWORD`) set, the APK is signed with your key; otherwise with this machine's debug key, which still installs fine. For APKs you hand out and update over time, always use the same key of your own
- `./gradlew assembleDebug` builds a debug version (package `app.airhand.android.debug`, installable next to the release)
- A malformed fingerprint fails the build (same rule as the desktop)
