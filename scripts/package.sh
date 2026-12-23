#!/usr/bin/env bash
# Build "NodeDB Studio.app" and a .dmg to install it from.
#
# Usage: scripts/package.sh [out_dir]    (default: <cargo target dir>/package)
#
# macOS only. Needs the Dioxus CLI at the version of the `dioxus` crate in
# Cargo.lock. Set DX to use a `dx` that is not on PATH.
#
# SIGN_IDENTITY names a "Developer ID Application" certificate. Without it the
# signature is ad hoc: the app runs on this Mac, and Gatekeeper blocks it on a
# Mac that downloads it. This script does not notarize.
set -euo pipefail

cd "$(dirname "$0")/.."
dx="${DX:-dx}"
identity="${SIGN_IDENTITY:--}"
name="NodeDB Studio"

if [[ "$(uname -s)" != Darwin ]]; then
  echo "package.sh: needs macOS; this host is $(uname -s)" >&2
  exit 2
fi
want="$(grep -A1 '^name = "dioxus"$' Cargo.lock | sed -n 's/^version = "\(.*\)"$/\1/p')"
have="$("$dx" --version 2>/dev/null | awk '{print $2}' || true)"
if [[ "$have" != "$want" ]]; then
  echo "package.sh: needs dx $want, found ${have:-none}; run: cargo install dioxus-cli --version $want --locked" >&2
  exit 2
fi

target_dir="$(cargo metadata --format-version 1 --no-deps |
  grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)"
version="$(cargo pkgid -p nodedb-studio | sed 's/.*[#@]//')"
out="${1:-$target_dir/package}"
app="$out/$name.app"
dmg="$out/NodeDB-Studio-$version-$(uname -m).dmg"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
"$dx" bundle --desktop --release -p nodedb-studio --package-types macos --out-dir "$work/dx"

# `dx` drops the space from the name and turns "DB" into "db".
mkdir -p "$out" "$work/image"
rm -rf "$app" "$dmg"
mv "$work/dx/NodedbStudio.app" "$app"
plutil -replace CFBundleName -string "$name" "$app/Contents/Info.plist"
plutil -replace CFBundleDisplayName -string "$name" "$app/Contents/Info.plist"

# The plist changed, so sign last. A real certificate also gets the hardened
# runtime and a timestamp, which notarization requires.
sign=(--force --sign "$identity")
[[ "$identity" == - ]] || sign+=(--options runtime --timestamp)
codesign "${sign[@]}" "$app"
codesign --verify --deep --strict "$app"

# The image shows the app beside a link to Applications: drag to install.
cp -R "$app" "$work/image/"
ln -s /Applications "$work/image/Applications"
hdiutil create -quiet -volname "$name" -srcfolder "$work/image" -format UDZO "$dmg"
[[ "$identity" == - ]] || codesign --force --sign "$identity" --timestamp "$dmg"

echo "$app"
echo "$dmg"
