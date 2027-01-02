#!/usr/bin/env bash
# MACOSX_DEPLOYMENT_TARGET=13.0 cargo build --locked --release --manifest-path desktop/Cargo.toml
# bash packaging/macos/build.sh [same Rust target passed to cargo --target]
set -euo pipefail
cd "$(dirname "$0")/../.."
umask 022

case "${1:-}" in
  "") release=target/release ;;
  aarch64-apple-darwin|x86_64-apple-darwin) release="target/$1/release" ;;
  *) echo "Unsupported macOS target: $1" >&2; exit 1 ;;
esac
binary="desktop/$release/airhand"
version=$(awk -F '"' '/^version[[:space:]]*=/ {print $2; exit}' desktop/Cargo.toml)
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?$ ]]; then
  echo "Invalid desktop version: $version" >&2
  exit 1
fi
machine=$(lipo -archs "$binary")
case "$machine:${1:-}" in
  arm64:|arm64:aarch64-apple-darwin) arch=arm64 ;;
  x86_64:|x86_64:x86_64-apple-darwin) arch=x64 ;;
  *) echo "Unexpected architecture for $binary: $machine" >&2; exit 1 ;;
esac

# Never merge into a previous bundle: stale resources invalidate its signature.
if [[ -e dist/Airhand.app || -L dist/Airhand.app ]]; then
  echo 'Move the previous dist/Airhand.app aside before packaging.' >&2
  exit 1
fi
mkdir -p dist
stage=$(mktemp -d dist/.airhand-macos.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT
app="$stage/volume/Airhand.app"
contents="$app/Contents"
plist="$contents/Info.plist"
mkdir -p "$contents/MacOS" "$contents/Resources/licenses"
install -m 755 "$binary" "$contents/MacOS/airhand"
install -m 644 assets/icons/icon.icns "$contents/Resources/icon.icns"
install -m 644 LICENSE assets/licenses/*.txt "$contents/Resources/licenses/"
install -m 644 packaging/macos/Info.plist "$plist"
base=${version%%-*}
build=$base
if [[ "$version" != "$base" ]]; then build="${base}fc${version##*.}"; fi
plutil -insert CFBundleShortVersionString -string "$base" "$plist"
plutil -insert CFBundleVersion -string "$build" "$plist"
plutil -insert AirhandVersion -string "$version" "$plist"
plutil -lint "$plist" packaging/macos/Entitlements.plist
codesign --force --sign - --options runtime --entitlements packaging/macos/Entitlements.plist "$app"
codesign --verify --strict --verbose=2 "$app"

ln -s /Applications "$stage/volume/Applications"
image="Airhand_${version}_macos-${arch}.dmg"
hdiutil create -volname Airhand -srcfolder "$stage/volume" -fs HFS+ -format UDZO "$stage/$image"
hdiutil verify "$stage/$image"
mv "$app" "$stage/$image" dist/
printf 'Built dist/Airhand.app and dist/%s\n' "$image"
