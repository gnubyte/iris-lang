#!/bin/sh
# Build the complete Iris toolchain: the `iris` executable plus the WebAssembly
# runtime that `iris build --target web` embeds into pages.
#
#   ./build.sh          build everything into ./target/release
#   ./build.sh test     also run the test suite
#
# Requires only a Rust toolchain. For the web runtime:  rustup target add wasm32-unknown-unknown
set -e

cargo build --release

if rustup target list --installed | grep -q '^wasm32-unknown-unknown$'; then
    cargo rustc --lib --release --target wasm32-unknown-unknown --crate-type cdylib -- -C link-arg=-zstack-size=16777216
    cp target/wasm32-unknown-unknown/release/iris_rt.wasm target/release/iris_web.wasm
    echo "web runtime: target/release/iris_web.wasm"
else
    echo "skipping the web runtime (run: rustup target add wasm32-unknown-unknown)"
fi

if [ "$1" = "test" ]; then
    cargo test --release
fi
echo "done: target/release/iris"
