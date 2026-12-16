#!/usr/bin/env bash
# 将 Airhand 网页控制台（airhand-web，主服务）+ 可选本机中转服务器（airhand-server）打包为飞牛 fnOS 应用（.fpk）。
#
# 用法示例：
#   ./feiniu/build-fpk.sh                         # 自动按当前机器架构打包（已导入证书则自动签名）
#   ./feiniu/build-fpk.sh --arch x86              # 构建 x86_64 飞牛安装包（platform=x86）
#   ./feiniu/build-fpk.sh --arch arm              # 构建 ARM64 飞牛安装包（platform=arm）
#   ./feiniu/build-fpk.sh --arch all              # 同时打包 x86_64 + ARM64 双架构（platform=all）
#   ./feiniu/build-fpk.sh --sign                  # 强制使用 fnpack 已导入的开发者证书正式签名
#   ./feiniu/build-fpk.sh --nosign                # 跳过签名（仅限本地调试）
#   ./feiniu/build-fpk.sh --key k.key --cert c.crt # 指定私钥和证书签名打包

set -euo pipefail

export PATH="${HOME}/.cargo/bin:${HOME}/.local/bin:${PATH}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
APP_NAME="cloud.skyp.airhand"
APP_SRC_DIR="${SCRIPT_DIR}/${APP_NAME}"
CACHE_DIR="${SCRIPT_DIR}/.cache"
OUT_DIR="${SCRIPT_DIR}/dist"
for zig_dir in "${CACHE_DIR}"/zig-*; do
  if [ -d "$zig_dir" ] && [ -x "${zig_dir}/zig" ]; then
    export PATH="${zig_dir}:${PATH}"
  fi
done

FNPACK_VERSION="${FNPACK_VERSION:-1.3.4}"
RELEASE_REPO="${AIRHAND_RELEASE_REPO:-sqlpxc/airhand}"

ARCH=""
RELAY_SOURCE="auto"  # auto | cargo | release | binary
CUSTOM_RELAY_BIN=""
CUSTOM_WEB_BIN=""
SIGN_MODE="auto"     # auto | nosign | sign
SIGN_KEY=""
SIGN_CERT=""
APP_VERSION=""
SKIP_UI_BUILD=0

usage() {
  cat <<EOF
Usage: $(basename "$0") [options]

Options:
  --arch <x86|arm|all>     目标飞牛硬件架构（默认按当前机器自动识别）
  --version <X.Y.Z>        指定飞牛应用包版本号（默认读取 feiniu/cloud.skyp.airhand/manifest，独立于 Airhand 主版本）
  --from-cargo             强制从本地源码编译 airhand-server（默认优先本地或官方 Release 预编译包）
  --from-release           从 GitHub Releases (${RELEASE_REPO}) 下载 airhand-server 并校验 SHA-256
  --web-binary <path>      使用已编译好的单架构 airhand-web 二进制文件
  --relay-binary <path>    使用已编译好的单架构 airhand-server 二进制文件
  --skip-ui-build          复用已构建的 client/dist 前端产物
  --sign                   强制使用 fnpack 已导入的开发者证书正式签名（上架使用）
  --nosign                 跳过证书签名（仅限本地调试）
  --key <developer.key>    指定签名私钥路径（自动启用正式签名）
  --cert <developer.crt>   指定签名证书路径（自动启用正式签名）
  --out-dir <dir>          输出目录（默认 feiniu/dist）
  -h, --help               显示帮助说明
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --arch)
      ARCH="${2:-}"
      shift 2
      ;;
    --version)
      APP_VERSION="${2:-}"
      shift 2
      ;;
    --from-cargo)
      RELAY_SOURCE="cargo"
      shift
      ;;
    --from-release)
      RELAY_SOURCE="release"
      shift
      ;;
    --web-binary)
      CUSTOM_WEB_BIN="${2:-}"
      shift 2
      ;;
    --relay-binary|--binary)
      RELAY_SOURCE="binary"
      CUSTOM_RELAY_BIN="${2:-}"
      shift 2
      ;;
    --skip-ui-build)
      SKIP_UI_BUILD=1
      shift
      ;;
    --sign)
      SIGN_MODE="sign"
      shift
      ;;
    --nosign)
      SIGN_MODE="nosign"
      shift
      ;;
    --key)
      SIGN_MODE="sign"
      SIGN_KEY="${2:-}"
      shift 2
      ;;
    --cert)
      SIGN_MODE="sign"
      SIGN_CERT="${2:-}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:-}"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "未知参数: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

host_fn_arch() {
  case "$(uname -m)" in
    x86_64|amd64) echo "x86" ;;
    aarch64|arm64) echo "arm" ;;
    *)
      echo "无法自动识别当前 CPU 架构 ($(uname -m))，请通过 --arch x86 或 --arch arm 指定。" >&2
      exit 1
      ;;
  esac
}

if [ -z "$ARCH" ]; then
  ARCH="$(host_fn_arch)"
fi

case "$ARCH" in
  x86|arm|all) ;;
  *)
    echo "--arch 仅支持 x86、arm 或 all（当前传入: ${ARCH}）" >&2
    exit 1
    ;;
esac

CARGO_VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "${REPO_ROOT}/Cargo.toml" | head -n 1)"
RELAY_RELEASE_VERSION="${AIRHAND_RELAY_VERSION:-${CARGO_VERSION}}"

if [ -z "$APP_VERSION" ]; then
  APP_VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*\([^[:space:]]*\).*/\1/p' "${APP_SRC_DIR}/manifest" | head -n 1)"
fi
if [ -z "$APP_VERSION" ]; then
  APP_VERSION="$CARGO_VERSION"
fi
if [ -z "$APP_VERSION" ]; then
  echo "无法从 manifest 或 Cargo.toml 解析版本号，请通过 --version 指定。" >&2
  exit 1
fi

ensure_fnpack() {
  if [ -n "${FNPACK_BIN:-}" ] && [ -x "${FNPACK_BIN}" ]; then
    printf '%s' "${FNPACK_BIN}"
    return 0
  fi
  if command -v fnpack >/dev/null 2>&1; then
    command -v fnpack
    return 0
  fi

  local os_name arch_name asset_suffix
  os_name="$(uname -s)"
  arch_name="$(uname -m)"
  case "${os_name}:${arch_name}" in
    Linux:x86_64|Linux:amd64) asset_suffix="linux-amd64" ;;
    Linux:aarch64|Linux:arm64) asset_suffix="linux-arm" ;;
    Darwin:x86_64) asset_suffix="darwin-amd64" ;;
    Darwin:arm64|Darwin:aarch64) asset_suffix="darwin-arm64" ;;
    *)
      echo "未找到 fnpack，且当前平台 (${os_name}/${arch_name}) 不支持自动下载，请先手动安装 fnpack。" >&2
      return 1
      ;;
  esac

  mkdir -p "$CACHE_DIR"
  local cached="${CACHE_DIR}/fnpack-${FNPACK_VERSION}-${asset_suffix}"
  if [ ! -x "$cached" ]; then
    local url="https://static2.fnnas.com/fnpack/fnpack-${FNPACK_VERSION}-${asset_suffix}"
    echo "==> 下载飞牛官方打包工具 fnpack (${FNPACK_VERSION}, ${asset_suffix})..." >&2
    if ! curl -fsSL --retry 3 --retry-delay 2 --retry-all-errors "$url" -o "${cached}.tmp"; then
      rm -f "${cached}.tmp"
      echo "错误：下载 fnpack 失败 (${url})" >&2
      return 1
    fi
    chmod +x "${cached}.tmp" || return 1
    mv -f "${cached}.tmp" "$cached" || return 1
  fi
  printf '%s' "$cached"
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$1"
  fi
}

build_client_ui() {
  local dest_www="$1"
  if [ "$SKIP_UI_BUILD" -eq 0 ] || [ ! -f "${REPO_ROOT}/client/dist/index.html" ]; then
    echo "==> 构建 Airhand 前端网页控制台 (client/)..." >&2
    if [ ! -d "${REPO_ROOT}/client/node_modules" ]; then
      (cd "${REPO_ROOT}/client" && npm ci --no-audit --no-fund)
    fi
    (cd "${REPO_ROOT}/client" && npm run build)
  fi
  mkdir -p "$dest_www"
  cp -R "${REPO_ROOT}/client/dist/." "$dest_www/"
}

build_web_binary() {
  local target_arch="$1" # x86 | arm
  local dest_bin="$2"

  if [ -n "$CUSTOM_WEB_BIN" ]; then
    if [ "$ARCH" = "all" ]; then
      echo "错误：--web-binary 仅适用于单架构打包。" >&2
      exit 1
    fi
    cp "$CUSTOM_WEB_BIN" "$dest_bin"
    chmod 755 "$dest_bin"
    return 0
  fi

  local rust_target zig_target env_upper env_lower
  case "$target_arch" in
    x86)
      rust_target="x86_64-unknown-linux-gnu"
      zig_target="x86_64-linux-gnu.2.31"
      env_upper="X86_64_UNKNOWN_LINUX_GNU"
      env_lower="x86_64_unknown_linux_gnu"
      ;;
    arm)
      rust_target="aarch64-unknown-linux-gnu"
      zig_target="aarch64-linux-gnu.2.31"
      env_upper="AARCH64_UNKNOWN_LINUX_GNU"
      env_lower="aarch64_unknown_linux_gnu"
      ;;
    *)
      echo "内部错误: 未知架构 ${target_arch}" >&2
      exit 1
      ;;
  esac

  if command -v zig >/dev/null 2>&1; then
    if command -v rustup >/dev/null 2>&1; then
      rustup target add "${rust_target}" >/dev/null 2>&1 || true
    fi
    local wrap_base="${CACHE_DIR}/zig-cc"
    mkdir -p "${wrap_base}/x86" "${wrap_base}/arm"
    cat > "${wrap_base}/x86/cc" <<'EOF'
#!/usr/bin/env bash
args=()
for a in "$@"; do
  case "$a" in
    --target=*|-Wl,--as-needed|-Wl,-Bdynamic|-Wl,-Bstatic|-Wl,--eh-frame-hdr|-Wl,--fix-cortex-a53-843419) ;;
    *) args+=("$a") ;;
  esac
done
exec zig cc -target x86_64-linux-gnu.2.31 "${args[@]}"
EOF
    cat > "${wrap_base}/arm/cc" <<'EOF'
#!/usr/bin/env bash
args=()
for a in "$@"; do
  case "$a" in
    --target=*|-Wl,--as-needed|-Wl,-Bdynamic|-Wl,-Bstatic|-Wl,--eh-frame-hdr|-Wl,--fix-cortex-a53-843419) ;;
    *) args+=("$a") ;;
  esac
done
exec zig cc -target aarch64-linux-gnu.2.31 "${args[@]}"
EOF
    cat > "${wrap_base}/ar" <<'EOF'
#!/usr/bin/env bash
exec zig ar "$@"
EOF
    chmod +x "${wrap_base}/x86/cc" "${wrap_base}/arm/cc" "${wrap_base}/ar"

    echo "==> 编译 airhand-web (${rust_target}, glibc 2.31)..." >&2
    (
      cd "${REPO_ROOT}/web"
      env \
        "CC_x86_64_unknown_linux_gnu=${wrap_base}/x86/cc" \
        "AR_x86_64_unknown_linux_gnu=${wrap_base}/ar" \
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=${wrap_base}/x86/cc" \
        "CC_aarch64_unknown_linux_gnu=${wrap_base}/arm/cc" \
        "AR_aarch64_unknown_linux_gnu=${wrap_base}/ar" \
        "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=${wrap_base}/arm/cc" \
        cargo build --release --locked --target "${rust_target}"
    )
    cp "${REPO_ROOT}/web/target/${rust_target}/release/airhand-web" "$dest_bin"
    chmod 755 "$dest_bin"
    return 0
  fi

  if [ "$(uname -s)" != "Linux" ] || [ "$target_arch" != "$(host_fn_arch)" ]; then
    echo "错误：跨平台/跨架构编译 Linux 版 airhand-web (${target_arch}) 需要安装 zig（例如 brew install zig 或 npm i -g @ziglang/cli），或使用 --web-binary 传入已编译的 Linux ELF 二进制。" >&2
    exit 1
  fi

  echo "==> 使用本机 cargo 编译 airhand-web (--release)..." >&2
  (cd "${REPO_ROOT}/web" && cargo build --release --locked)
  cp "${REPO_ROOT}/web/target/release/airhand-web" "$dest_bin"
  chmod 755 "$dest_bin"
}

fetch_release_relay_binary() {
  local target_arch="$1" # x86 | arm
  local dest_bin="$2"
  local rel_arch
  case "$target_arch" in
    x86) rel_arch="x64" ;;
    arm) rel_arch="arm64" ;;
    *) echo "内部错误: 未知架构 ${target_arch}" >&2; exit 1 ;;
  esac

  mkdir -p "${CACHE_DIR}/releases/v${RELAY_RELEASE_VERSION}"
  local tarball_name="airhand-server_${RELAY_RELEASE_VERSION}_linux-${rel_arch}.tar.gz"
  local tarball_path="${CACHE_DIR}/releases/v${RELAY_RELEASE_VERSION}/${tarball_name}"
  local sums_path="${CACHE_DIR}/releases/v${RELAY_RELEASE_VERSION}/SHA256SUMS.txt"
  local base_url="https://github.com/${RELEASE_REPO}/releases/download/v${RELAY_RELEASE_VERSION}"

  if [ ! -f "$sums_path" ]; then
    echo "==> 下载校验文件 ${base_url}/SHA256SUMS.txt ..." >&2
    curl -fsSL --retry 3 --retry-delay 2 --retry-all-errors "${base_url}/SHA256SUMS.txt" -o "${sums_path}.tmp"
    mv -f "${sums_path}.tmp" "$sums_path"
  fi

  if [ ! -f "$tarball_path" ]; then
    echo "==> 下载预编译中转服务器 ${base_url}/${tarball_name} ..." >&2
    curl -fsSL --retry 3 --retry-delay 2 --retry-all-errors "${base_url}/${tarball_name}" -o "${tarball_path}.tmp"
    mv -f "${tarball_path}.tmp" "$tarball_path"
  fi

  local expected_sha actual_sha
  expected_sha="$(awk -v f="$tarball_name" '$2 == f || $2 == "*"f {print $1}' "$sums_path" | head -n 1)"
  if [ -z "$expected_sha" ]; then
    echo "错误：在 SHA256SUMS.txt 中未找到 ${tarball_name} 的校验值。" >&2
    exit 1
  fi
  actual_sha="$(sha256_file "$tarball_path")"
  if [ "$expected_sha" != "$actual_sha" ]; then
    echo "错误：${tarball_name} SHA-256 校验失败（期望 ${expected_sha}，实际 ${actual_sha}）。" >&2
    rm -f "$tarball_path"
    exit 1
  fi

  local extract_dir
  extract_dir="$(mktemp -d)"
  tar -xzf "$tarball_path" -C "$extract_dir"
  local extracted_bin="${extract_dir}/airhand-server_${RELAY_RELEASE_VERSION}_linux-${rel_arch}/airhand-server"
  if [ ! -f "$extracted_bin" ]; then
    rm -rf "$extract_dir"
    echo "错误：压缩包内未找到 airhand-server 二进制文件。" >&2
    exit 1
  fi
  cp "$extracted_bin" "$dest_bin"
  chmod 755 "$dest_bin"
  rm -rf "$extract_dir"
}

prepare_relay_binary() {
  local target_arch="$1" # x86 | arm
  local dest_bin="$2"

  if [ "$RELAY_SOURCE" = "binary" ]; then
    if [ "$ARCH" = "all" ]; then
      echo "错误：--relay-binary 仅适用于单架构打包。" >&2
      exit 1
    fi
    cp "$CUSTOM_RELAY_BIN" "$dest_bin"
    chmod 755 "$dest_bin"
    return 0
  fi

  if [ "$RELAY_SOURCE" = "cargo" ]; then
    if [ "$(uname -s)" != "Linux" ] || [ "$target_arch" != "$(host_fn_arch)" ]; then
      echo "错误：--from-cargo 当前仅支持在 Linux 同架构下直接编译 airhand-server，跨平台/跨架构请使用默认 Release 预编译包。" >&2
      exit 1
    fi
    echo "==> 使用 cargo 编译 airhand-server (--release)..." >&2
    (cd "$REPO_ROOT" && cargo build --release --locked -p airhand-server)
    cp "${REPO_ROOT}/target/release/airhand-server" "$dest_bin"
    chmod 755 "$dest_bin"
    return 0
  fi

  if [ "$RELAY_SOURCE" = "release" ]; then
    fetch_release_relay_binary "$target_arch" "$dest_bin"
    return 0
  fi

  if [ "$(uname -s)" = "Linux" ] && [ "$target_arch" = "$(host_fn_arch)" ] && [ -x "${REPO_ROOT}/target/release/airhand-server" ]; then
    echo "==> 使用本地已编译二进制 target/release/airhand-server" >&2
    cp "${REPO_ROOT}/target/release/airhand-server" "$dest_bin"
    chmod 755 "$dest_bin"
    return 0
  fi

  fetch_release_relay_binary "$target_arch" "$dest_bin"
}

FNPACK="$(ensure_fnpack)"
[ -x "$FNPACK" ] || exit 1

STAGE_ROOT="$(mktemp -d)"
BUILD_WORK="$(mktemp -d)"
trap 'rm -rf "$STAGE_ROOT" "$BUILD_WORK"' EXIT

STAGE_APP="${STAGE_ROOT}/${APP_NAME}"
cp -R "$APP_SRC_DIR" "$STAGE_APP"
rm -f "${STAGE_APP}/app/bin/.gitkeep" "${STAGE_APP}/app/www/.gitkeep"
find "$STAGE_APP" \( -name '.DS_Store' -o -name '*.pyc' \) -delete
find "$STAGE_APP" -type d -name '__pycache__' -exec rm -rf {} +

build_client_ui "${STAGE_APP}/app/www"
chmod 755 "${STAGE_APP}/cmd/"*

if [ "$ARCH" = "x86" ]; then
  build_web_binary "x86" "${STAGE_APP}/app/bin/airhand-web"
  prepare_relay_binary "x86" "${STAGE_APP}/app/bin/airhand-server"
elif [ "$ARCH" = "arm" ]; then
  build_web_binary "arm" "${STAGE_APP}/app/bin/airhand-web"
  prepare_relay_binary "arm" "${STAGE_APP}/app/bin/airhand-server"
else
  build_web_binary "x86" "${STAGE_APP}/app/bin/airhand-web-x86_64"
  build_web_binary "arm" "${STAGE_APP}/app/bin/airhand-web-aarch64"
  prepare_relay_binary "x86" "${STAGE_APP}/app/bin/airhand-server-x86_64"
  prepare_relay_binary "arm" "${STAGE_APP}/app/bin/airhand-server-aarch64"
fi

python3 - "${STAGE_APP}/manifest" "$APP_VERSION" "$ARCH" <<'PY'
import re
import sys

manifest_path, version, platform = sys.argv[1], sys.argv[2], sys.argv[3]
with open(manifest_path, "r", encoding="utf-8") as fh:
    content = fh.read()
content = re.sub(r"^version\s*=.*$", f"version={version}", content, count=1, flags=re.M)
content = re.sub(r"^platform\s*=.*$", f"platform={platform}", content, count=1, flags=re.M)
with open(manifest_path, "w", encoding="utf-8") as fh:
    fh.write(content)
PY

if [ "$SIGN_MODE" = "auto" ]; then
  if [ -n "$SIGN_KEY" ] || [ -n "$SIGN_CERT" ] || { [ -f "${HOME}/.config/fnpack/certificates/developer.key" ] && [ -f "${HOME}/.config/fnpack/certificates/developer.crt" ]; }; then
    SIGN_MODE="sign"
  else
    SIGN_MODE="nosign"
  fi
fi

BUILD_ARGS=(build --directory "$STAGE_APP")
if [ "$SIGN_MODE" = "nosign" ]; then
  BUILD_ARGS+=(--nosign)
else
  [ -n "$SIGN_KEY" ] && BUILD_ARGS+=(--key "$SIGN_KEY")
  [ -n "$SIGN_CERT" ] && BUILD_ARGS+=(--cert "$SIGN_CERT")
fi

mkdir -p "$OUT_DIR"
echo "==> 执行 fnpack 打包 (version=${APP_VERSION}, platform=${ARCH}, sign=${SIGN_MODE})..."
(cd "$BUILD_WORK" && "$FNPACK" "${BUILD_ARGS[@]}")

FINAL_FPK="${OUT_DIR}/${APP_NAME}_${APP_VERSION}_${ARCH}.fpk"
mv -f "${BUILD_WORK}/${APP_NAME}.fpk" "$FINAL_FPK"

if [ "$SIGN_MODE" = "sign" ]; then
  mkdir -p "${OUT_DIR}/signed-${ARCH}"
  cp -f "$FINAL_FPK" "${OUT_DIR}/signed-${ARCH}/${APP_NAME}.fpk"
fi

echo "==> 打包完成: ${FINAL_FPK} ($(du -h "$FINAL_FPK" | awk '{print $1}'))"
