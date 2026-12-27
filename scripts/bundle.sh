#!/bin/sh
# Builds dist/expose-desk.app. Signs with $SIGN_IDENTITY, or the certificate of cert.sh, or ad-hoc.
set -eu
cd "$(dirname "$0")/.."

export MACOSX_DEPLOYMENT_TARGET=14.0
cargo build --release

app=dist/expose-desk.app
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "${CARGO_TARGET_DIR:-target}/release/expose-desk" "$app/Contents/MacOS/"
sed "s/VERSION/$version/" packaging/Info.plist > "$app/Contents/Info.plist"
cp packaging/AppIcon.icns "$app/Contents/Resources/"
local="expose-desk local"
security find-certificate -c "$local" >/dev/null 2>&1 || local=-
codesign --force --options runtime --sign "${SIGN_IDENTITY:-$local}" "$app"

echo "$app: binary $(stat -f %z "$app/Contents/MacOS/expose-desk") bytes"
