#!/bin/sh
# Makes web/qr.wasm. The result is in git, so only a change in qr/ needs this.
# It needs the WebAssembly target: rustup target add wasm32-unknown-unknown
set -eu
cd "$(dirname "$0")"
# No local paths in the result.
export RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}= --remap-path-prefix=$PWD="
cargo build --release --locked --target wasm32-unknown-unknown --target-dir ../target/qr
install -m 644 ../target/qr/wasm32-unknown-unknown/release/qr.wasm ../web/qr.wasm
