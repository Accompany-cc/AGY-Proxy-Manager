#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
source ./toolchain.sh

if [[ ! -d node_modules ]]; then
  npm ci --offline --ignore-scripts --no-audit --no-fund || npm ci --ignore-scripts --no-audit --no-fund
fi

npm run build
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo clippy --locked --manifest-path src-tauri/Cargo.toml --tests -- -D warnings
cargo xwin clippy --manifest-path src-tauri/Cargo.toml --target x86_64-pc-windows-msvc --tests --locked -- -D warnings
npm run tauri -- build --runner cargo-xwin --target x86_64-pc-windows-msvc --ci -- --locked

release=src-tauri/target/x86_64-pc-windows-msvc/release
sha256sum "$release/agy-proxy-manager.exe" "$release"/bundle/nsis/*-setup.exe
ls -lh "$release/agy-proxy-manager.exe" "$release"/bundle/nsis/*-setup.exe
