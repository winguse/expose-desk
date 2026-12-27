#!/bin/sh
# Builds dist/expose-desk.app. Signs with $SIGN_IDENTITY, or an Apple Development certificate, or the
# certificate of cert.sh, or ad-hoc. Only with one from Apple, the Keychain does not ask after each build.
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
apple=$(security find-identity -v -p codesigning | sed -n 's/.*"\(Apple Development: .*\)".*/\1/p' | head -1)
codesign --force --options runtime --sign "${SIGN_IDENTITY:-${apple:-$local}}" "$app"

echo "$app: binary $(stat -f %z "$app/Contents/MacOS/expose-desk") bytes"
