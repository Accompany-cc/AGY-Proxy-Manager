#!/usr/bin/env bash
# Optional local layout for the Ubuntu cargo-xwin / LLVM 20 toolchain.
base=${AGY_BUILD_HOME:-$HOME/.local/share/agy-tauri-build}
if [[ -x "$base/bin/cargo-xwin" ]]; then
    export RUSTUP_HOME="$base/rustup" CARGO_HOME="$base/cargo" XDG_CACHE_HOME="$base/cache"
    export PATH="$base/bin:$CARGO_HOME/bin:$base/opt/usr/lib/llvm-20/bin:$base/opt/usr/bin:$PATH"
    export LD_LIBRARY_PATH="$base/opt/usr/lib/x86_64-linux-gnu:$base/opt/usr/lib/llvm-20/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    export PKG_CONFIG_PATH="$base/opt/usr/lib/x86_64-linux-gnu/pkgconfig:$base/opt/usr/share/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
    export NSISDIR="$base/opt/usr/share/nsis"
    export npm_config_cache="$base/npm"
fi
