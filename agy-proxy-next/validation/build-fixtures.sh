#!/usr/bin/env bash
# Test-only fixtures for Windows offline/loopback validation. Never ship inside NSIS.
# Usage: ./validation/build-fixtures.sh [--offline-only]
#   --offline-only  Build only PipeServerTests.exe and copy OfflineAcceptance.ps1.
#                   Does not read release artifacts, dist, Beta 2 baseline or Probe.
#   no option       Original full fixture mode: BetaEcho/Probe/RustEcho/PipeServerTests
#                   plus TrayProbe.ps1, Continuity.ps1, README.md and OfflineAcceptance.ps1.
set -euo pipefail
cd "$(dirname "$0")/.."
source ./toolchain.sh

mode=""
if [[ $# -gt 0 ]]; then
    if [[ $# -eq 1 && "$1" == "--offline-only" ]]; then
        mode="offline"
    else
        echo "usage: $0 [--offline-only]" >&2
        exit 2
    fi
fi

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p src-tauri/target
out=$(mktemp -d "$PWD/src-tauri/target/fixtures-XXXXXXXX")

if [[ "$mode" == "offline" ]]; then
    export CARGO_NET_OFFLINE=true
    # The test binary compiles desktop.rs (generate_context!), which needs a frontendDist
    # directory to exist. Avoid depending on product dist/release output if it is absent.
    if [[ ! -d dist ]]; then
        mkdir -p "$work/offline-dist"
        export TAURI_CONFIG="{\"build\":{\"frontendDist\":\"$work/offline-dist\"}}"
    fi
fi

if [[ "$mode" != "offline" ]]; then
    git -C .. archive d7d6b4ab9bacf8ed3fc4baa5bbc861aa92a19dd2 -- AGY-Proxy-Manager/src AGY-Proxy-Manager/AgyProxy.png start-chinese-proxy.ps1 LICENSE | tar -x -C "$work"
    mkdir -p "$work/agy-proxy-next/src-tauri"
    cp -r dist "$work/agy-proxy-next/"
    cp -r src-tauri/{Cargo.toml,Cargo.lock,build.rs,capabilities,src,icons,tauri.conf.json} "$work/agy-proxy-next/src-tauri/"

    python3 -I -c '
from pathlib import Path
import sys
base = Path(sys.argv[1])
for file, before, after in [
    ("AGY-Proxy-Manager/src/Entry.cs", "Path.Combine(Environment.SystemDirectory, \"OpenSSH\", \"ssh.exe\")", "Path.Combine(AppContext.BaseDirectory, \"Probe.exe\")"),
    ("agy-proxy-next/src-tauri/src/ssh.rs", "Command::new(system_ssh()?)", "Command::new(std::env::current_exe()?.with_file_name(\"Probe.exe\"))")
]:
    path = base / file
    text = path.read_bytes()
    if text.count(before.encode()) != 1:
        raise SystemExit("Stale baseline: " + file)
    path.write_bytes(text.replace(before.encode(), after.encode()))
' "$work"

    dotnet publish validation/Probe.csproj -c Release -o "$out"
    dotnet publish "$work/AGY-Proxy-Manager/src/AgyProxyManager.csproj" -c Release -p:EnableWindowsTargeting=true -r win-x64 --self-contained false -p:PublishSingleFile=true -o "$work/net"
    cp "$work/net/AgyProxyManager.exe" "$out/BetaEcho.exe"

    cp -a --reflink=auto src-tauri/target/{release,x86_64-pc-windows-msvc} "$work/"
    CARGO_TARGET_DIR="$work" cargo xwin build --manifest-path "$work/agy-proxy-next/src-tauri/Cargo.toml" --release --target x86_64-pc-windows-msvc --features tauri/custom-protocol --locked
    cp "$work/x86_64-pc-windows-msvc/release/agy-proxy-manager.exe" "$out/RustEcho.exe"
fi

# Compile Windows named-pipe & core test executable separately from the product NSIS bundle.
pipe_test_exe=$(CARGO_TARGET_DIR="$work" cargo xwin test --manifest-path src-tauri/Cargo.toml --target x86_64-pc-windows-msvc --no-run --locked --message-format=json \
  | python3 -c '
import sys, json
exes = []
for line in sys.stdin:
    if not line.startswith("{"):
        continue
    m = json.loads(line)
    if m.get("reason") != "compiler-artifact":
        continue
    prof = m.get("profile") or {}
    exe = m.get("executable")
    if exe and exe.lower().endswith(".exe") and prof.get("test") is True:
        exes.append(exe)
if len(exes) != 1:
    raise SystemExit("expected exactly one test executable, got %r" % (exes,))
print(exes[0])
')
cp "$pipe_test_exe" "$out/PipeServerTests.exe"

cp validation/OfflineAcceptance.ps1 "$out/"
if [[ "$mode" != "offline" ]]; then
    cp validation/TrayProbe.ps1 validation/Continuity.ps1 validation/README.md "$out/"
    sha256sum "$out"/*.exe
    echo "Fixtures written to: $out"
else
    sha256sum "$out/PipeServerTests.exe"
    echo "Offline fixtures written to: $out"
    echo "Windows TEMP folder must contain only OfflineAcceptance.ps1 and PipeServerTests.exe."
fi
