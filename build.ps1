# Build the complete Iris toolchain on Windows: the `iris` executable plus the
# WebAssembly runtime that `iris build --target web` embeds into pages.
#
#   ./build.ps1            build everything into ./target/release
#   ./build.ps1 -Test      also run the test suite
#
# Requires only a Rust toolchain. For the web runtime:  rustup target add wasm32-unknown-unknown
param([switch]$Test)
$ErrorActionPreference = "Stop"

cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$targets = rustup target list --installed
if ($targets -contains "wasm32-unknown-unknown") {
    cargo rustc --lib --release --target wasm32-unknown-unknown --crate-type cdylib -- -C link-arg=-zstack-size=16777216
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Copy-Item target/wasm32-unknown-unknown/release/iris_rt.wasm target/release/iris_web.wasm -Force
    Write-Host "web runtime: target/release/iris_web.wasm"
} else {
    Write-Host "skipping the web runtime (run: rustup target add wasm32-unknown-unknown)"
}

if ($Test) {
    cargo test --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
Write-Host "done: target/release/iris.exe"
