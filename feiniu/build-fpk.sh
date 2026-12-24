#!/usr/bin/env bash
# 基于上游 sqlpxc/airhand 官方预编译产物组装飞牛 fnOS 应用安装包（.fpk，x86）。
#
# 上游产物来源：
#   - airhand-server：https://github.com/sqlpxc/airhand/releases/download/v<version>/airhand-server_<version>_linux-x64.tar.gz（校验 SHA256SUMS.txt）
#   - airhand-web + www：ghcr.io/sqlpxc/airhand-web:<version>（或通过 --web-binary / --www-dir 传入）

set -euo pipefail

export PATH="${HOME}/.local/bin:${PATH}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_NAME="cloud.skyp.airhand"
APP_SRC_DIR="${SCRIPT_DIR}/${APP_NAME}"
CACHE_DIR="${SCRIPT_DIR}/.cache"
OUT_DIR="${SCRIPT_DIR}/dist"

FNPACK_VERSION="${FNPACK_VERSION:-1.3.4}"
RELEASE_REPO="${AIRHAND_RELEASE_REPO:-sqlpxc/airhand}"
WEB_IMAGE_REPO="${AIRHAND_WEB_IMAGE:-ghcr.io/sqlpxc/airhand-web}"

ARCH="x86"
APP_VERSION=""
UPSTREAM_VERSION=""
CUSTOM_RELAY_BIN=""
CUSTOM_WEB_BIN=""
CUSTOM_WWW_DIR=""
SIGN_MODE="auto"     # auto | nosign | sign
SIGN_KEY=""
SIGN_CERT=""

usage() {
  cat <<EOF
Usage: $(basename "$0") [options]

Options:
  --arch <x86>             目标飞牛硬件架构（当前仅支持 x86）
  --version <X.Y.Z>        飞牛应用包版本号（默认读取 manifest）
  --upstream-version <ver> 上游 sqlpxc/airhand Release 版本号（默认与 --version 相同）
  --relay-binary <path>    使用本地已有的 airhand-server 二进制文件
  --web-binary <path>      使用本地已有的 airhand-web 二进制文件
  --www-dir <dir>          使用本地已有的前端静态目录（含 index.html）
  --sign                   强制使用 fnpack 已导入的开发者证书正式签名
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
    --upstream-version)
      UPSTREAM_VERSION="${2:-}"
      shift 2
      ;;
    --relay-binary)
      CUSTOM_RELAY_BIN="${2:-}"
      shift 2
      ;;
    --web-binary)
      CUSTOM_WEB_BIN="${2:-}"
      shift 2
      ;;
    --www-dir)
      CUSTOM_WWW_DIR="${2:-}"
      shift 2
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

if [ "$ARCH" != "x86" ]; then
  echo "错误：当前仅支持 --arch x86（传入: ${ARCH}）。" >&2
  exit 1
fi

if [ -z "$APP_VERSION" ]; then
  APP_VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*\([^[:space:]]*\).*/\1/p' "${APP_SRC_DIR}/manifest" | head -n 1)"
fi
if [ -z "$APP_VERSION" ]; then
  echo "无法从 manifest 解析版本号，请通过 --version 指定。" >&2
  exit 1
fi
if [ -z "$UPSTREAM_VERSION" ]; then
  UPSTREAM_VERSION="$APP_VERSION"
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
      echo "未找到 fnpack，且当前平台 (${os_name}/${arch_name}) 不支持自动下载。" >&2
      return 1
      ;;
  esac

  mkdir -p "$CACHE_DIR"
  local cached="${CACHE_DIR}/fnpack-${FNPACK_VERSION}-${asset_suffix}"
  if [ ! -x "$cached" ]; then
    local url="https://static2.fnnas.com/fnpack/fnpack-${FNPACK_VERSION}-${asset_suffix}"
    echo "==> 下载飞牛官方打包工具 fnpack (${FNPACK_VERSION}, ${asset_suffix})..." >&2
    curl -fsSL --retry 3 --retry-delay 2 "$url" -o "${cached}.tmp"
    chmod +x "${cached}.tmp"
    mv -f "${cached}.tmp" "$cached"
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

fetch_upstream_relay() {
  local dest_bin="$1"
  if [ -n "$CUSTOM_RELAY_BIN" ]; then
    cp "$CUSTOM_RELAY_BIN" "$dest_bin"
    chmod 755 "$dest_bin"
    return 0
  fi

  mkdir -p "${CACHE_DIR}/releases/v${UPSTREAM_VERSION}"
  local tarball_name="airhand-server_${UPSTREAM_VERSION}_linux-x64.tar.gz"
  local tarball_path="${CACHE_DIR}/releases/v${UPSTREAM_VERSION}/${tarball_name}"
  local sums_path="${CACHE_DIR}/releases/v${UPSTREAM_VERSION}/SHA256SUMS.txt"
  local base_url="https://github.com/${RELEASE_REPO}/releases/download/v${UPSTREAM_VERSION}"

  if [ ! -f "$sums_path" ]; then
    echo "==> 下载校验文件 ${base_url}/SHA256SUMS.txt ..." >&2
    curl -fsSL --retry 3 --retry-delay 2 "${base_url}/SHA256SUMS.txt" -o "${sums_path}.tmp"
    mv -f "${sums_path}.tmp" "$sums_path"
  fi

  if [ ! -f "$tarball_path" ]; then
    echo "==> 下载上游中转服务器 ${base_url}/${tarball_name} ..." >&2
    curl -fsSL --retry 3 --retry-delay 2 "${base_url}/${tarball_name}" -o "${tarball_path}.tmp"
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
  echo "==> 已通过 SHA-256 校验: ${tarball_name} (${actual_sha})" >&2

  local extract_dir
  extract_dir="$(mktemp -d)"
  tar -xzf "$tarball_path" -C "$extract_dir"
  local extracted_bin="${extract_dir}/airhand-server_${UPSTREAM_VERSION}_linux-x64/airhand-server"
  if [ ! -f "$extracted_bin" ]; then
    rm -rf "$extract_dir"
    echo "错误：压缩包内未找到 airhand-server 二进制文件。" >&2
    exit 1
  fi
  cp "$extracted_bin" "$dest_bin"
  chmod 755 "$dest_bin"
  rm -rf "$extract_dir"
}

fetch_upstream_clients() {
  local dest_dir="$1"
  local rel_dir="${CACHE_DIR}/releases/v${UPSTREAM_VERSION}"
  local sums_path="${rel_dir}/SHA256SUMS.txt"
  local base_url="https://github.com/${RELEASE_REPO}/releases/download/v${UPSTREAM_VERSION}"

  mkdir -p "$rel_dir" "$dest_dir"
  if [ ! -f "$sums_path" ]; then
    echo "==> 下载校验文件 ${base_url}/SHA256SUMS.txt ..." >&2
    curl -fsSL --retry 3 --retry-delay 2 "${base_url}/SHA256SUMS.txt" -o "${sums_path}.tmp"
    mv -f "${sums_path}.tmp" "$sums_path"
  fi

  local count=0
  while read -r expected_sha filename; do
    filename="${filename#\*}"
    case "$filename" in
      Airhand_*)
        local file_path="${rel_dir}/${filename}"
        if [ ! -f "$file_path" ]; then
          echo "==> 下载上游客户端 ${base_url}/${filename} ..." >&2
          curl -fsSL --retry 3 --retry-delay 2 "${base_url}/${filename}" -o "${file_path}.tmp"
          mv -f "${file_path}.tmp" "$file_path"
        fi
        local actual_sha
        actual_sha="$(sha256_file "$file_path")"
        if [ "$expected_sha" != "$actual_sha" ]; then
          echo "错误：${filename} SHA-256 校验失败（期望 ${expected_sha}，实际 ${actual_sha}）。" >&2
          rm -f "$file_path"
          exit 1
        fi
        echo "==> 已通过 SHA-256 校验: ${filename}" >&2
        cp "$file_path" "${dest_dir}/${filename}"
        count=$((count + 1))
        ;;
    esac
  done < "$sums_path"

  if [ "$count" -eq 0 ]; then
    echo "错误：在 SHA256SUMS.txt 中未找到任何 Airhand_* 客户端产物。" >&2
    exit 1
  fi
  cp "$sums_path" "${dest_dir}/SHA256SUMS.txt"
  echo "==> 已集成 ${count} 个全平台客户端安装包到 app/www/downloads/" >&2
}

fetch_upstream_web() {
  local dest_bin="$1"
  local dest_www="$2"

  if [ -n "$CUSTOM_WEB_BIN" ]; then
    cp "$CUSTOM_WEB_BIN" "$dest_bin"
    chmod 755 "$dest_bin"
  fi

  if [ -n "$CUSTOM_WWW_DIR" ]; then
    mkdir -p "$dest_www"
    cp -R "${CUSTOM_WWW_DIR}/." "$dest_www/"
  else
    local client_dir="${SCRIPT_DIR}/../client"
    if [ ! -f "${client_dir}/package.json" ]; then
      echo "错误：未找到前端源码目录 ${client_dir}，请使用 --www-dir 指定已构建目录。" >&2
      exit 1
    fi
    echo "==> 构建修改后的 client/ 前端控制台（保留全平台客户端下载与 HTTP 兼容改动）..." >&2
    (cd "$client_dir" && npm ci --no-audit --no-fund && npx vite build --base=./)
    mkdir -p "$dest_www"
    cp -R "${client_dir}/dist/." "$dest_www/"
  fi

  if [ -n "$CUSTOM_WEB_BIN" ]; then
    return 0
  fi

  if ! command -v docker >/dev/null 2>&1; then
    echo "错误：未安装 docker，无法自动从 ${WEB_IMAGE_REPO}:${APP_VERSION} 提取 airhand-web；请使用 --web-binary。" >&2
    exit 1
  fi

  local image="${WEB_IMAGE_REPO}:${APP_VERSION}"
  echo "==> 仅从上游镜像提取 airhand-web 二进制（不使用纯上游 index.html）: ${image} (linux/amd64)..." >&2
  docker pull --platform linux/amd64 "$image"
  local cid
  cid="$(docker create --platform linux/amd64 "$image")"
  trap 'docker rm -f "$cid" >/dev/null 2>&1 || true' RETURN

  docker cp "${cid}:/usr/local/bin/airhand-web" "$dest_bin"
  chmod 755 "$dest_bin"
  docker rm -f "$cid" >/dev/null 2>&1 || true
  trap - RETURN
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

chmod 755 "${STAGE_APP}/cmd/"*

fetch_upstream_relay "${STAGE_APP}/app/bin/airhand-server"
fetch_upstream_web "${STAGE_APP}/app/bin/airhand-web" "${STAGE_APP}/app/www"
fetch_upstream_clients "${STAGE_APP}/app/www/downloads"

if [ -f "${SCRIPT_DIR}/gateway/main.go" ]; then
  if command -v go >/dev/null 2>&1; then
    echo "==> 编译飞牛统一网关中间层 (fnnas-gateway, linux/amd64)..."
    (cd "${SCRIPT_DIR}/gateway" && CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath -ldflags="-s -w" -o "${STAGE_APP}/app/bin/fnnas-gateway" .)
    chmod 755 "${STAGE_APP}/app/bin/fnnas-gateway"
  else
    echo "警告：未找到 go 编译器，跳过编译 fnnas-gateway。" >&2
  fi
fi

if [ ! -f "${STAGE_APP}/app/www/index.html" ]; then
  echo "错误：缺少前端静态文件 ${STAGE_APP}/app/www/index.html" >&2
  exit 1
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
  if [ -n "$SIGN_KEY" ] || [ -n "$SIGN_CERT" ] \
    || { [ -f "${HOME}/.config/fnpack/certificates/developer.key" ] && [ -f "${HOME}/.config/fnpack/certificates/developer.crt" ]; } \
    || { [ -f "${HOME}/Library/Application Support/fnpack/certificates/developer.key" ] && [ -f "${HOME}/Library/Application Support/fnpack/certificates/developer.crt" ]; }; then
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
