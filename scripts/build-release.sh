#!/usr/bin/env bash
# build-release.sh — build the ACM-twin v0.1.0 release binaries.
#
# What it does, honestly:
# - Always builds the Linux/macOS host binaries with
#   `cargo build --release --features acm-ai/mistral` (the release
#   profile in the workspace Cargo.toml: opt-level 3, symbols
#   stripped, no LTO). The mistral feature is what lets the
#   shipped app run its default model (Qwen3-0.6B, in-process):
#   without it the node starts but chat refuses every turn, even
#   with a model installed, because the binary cannot load one.
# - Cross-compiles for Windows (x86_64-pc-windows-gnu) ONLY when a
#   MinGW linker is installed; otherwise it says so and moves on.
#   It never fakes a binary it did not build.
# - macOS binaries are built only on a Mac (the macOS SDK is not
#   available on Linux). On Linux it says so and moves on.
# - Writes SHA-256 checksums for every binary actually produced
#   to target/release/SHA256SUMS.txt, and prints a summary table
#   at the end: built here vs. needs a CI/maintainer build.
#
# Usage:
#   ./scripts/build-release.sh            # host build (+ Windows if possible)
#   ./scripts/build-release.sh --all      # also try aarch64 Linux if a linker exists
#
# The canonical release build is
# `cargo build --release --features acm-ai/mistral`. This
# script is a wrapper that records what was actually produced.
# CI (see .github/workflows/release.yml) runs the same build on
# ubuntu, windows and macOS runners, where each OS builds natively.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

HOST_TARGET="$(rustc -vV | awk '/^host:/ {print $2}')"
HOST_OS="$(uname -s)"
echo "ACM-twin release build"
echo "  host target: $HOST_TARGET"
echo "  rustc: $(rustc --version)"
echo

# Binaries the release ships. The node and setup binaries are the
# release; twin/demo/bench are developer tools built alongside.
BINS="acm-setup node twin demo bench acm-node"

declare -a BUILT=()
declare -a FAILED=()

build_bins_for_target() {
    local target="$1"
    local label="$2"
    for bin in $BINS; do
        echo "--- building $bin for $label ($target)"
        # The host build runs without --target, so its binaries
        # land in the usual target/release/. Cross builds pass
        # --target and land in target/<triple>/release/.
        if [ "$target" = "$HOST_TARGET" ]; then
            target_flag=()
        else
            target_flag=(--target "$target")
        fi
        if cargo build --release --features acm-ai/mistral --bin "$bin" "${target_flag[@]}" 2>"$ROOT/target/build-$bin-$target.log"; then
            BUILT+=("$target/$bin")
        else
            echo "FAILED: $bin for $target (see target/build-$bin-$target.log)"
            FAILED+=("$target/$bin")
        fi
    done
}

# 1. Host build — always attempted.
build_bins_for_target "$HOST_TARGET" "host ($HOST_OS)"

# 2. Windows (GNU) — only with a MinGW cross-linker.
if command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
    if rustup target list --installed 2>/dev/null | grep -qx "x86_64-pc-windows-gnu"; then
        build_bins_for_target "x86_64-pc-windows-gnu" "Windows (MinGW)"
    else
        echo "--- Windows: MinGW linker found but target x86_64-pc-windows-gnu is not installed"
        echo "    run: rustup target add x86_64-pc-windows-gnu"
        FAILED+=("x86_64-pc-windows-gnu/(target not installed)")
    fi
else
    echo "--- Windows: NOT BUILT HERE (no x86_64-w64-mingw32-gcc cross-linker on this machine)"
    echo "    A Windows binary needs a Windows runner or MinGW — see RELEASE.md / CI."
    FAILED+=("x86_64-pc-windows-gnu/(no MinGW linker)")
fi

# 3. macOS — only on a Mac. There is no macOS SDK on Linux.
if [ "$HOST_OS" = "Darwin" ]; then
    for target in aarch64-apple-darwin x86_64-apple-darwin; do
        if rustup target list --installed 2>/dev/null | grep -qx "$target"; then
            build_bins_for_target "$target" "macOS"
        else
            echo "--- macOS $target: target not installed (rustup target add $target)"
            FAILED+=("$target/(target not installed)")
        fi
    done
else
    echo "--- macOS: NOT BUILT HERE (no macOS SDK on $HOST_OS)"
    echo "    macOS binaries need a Mac runner — see RELEASE.md / CI."
    FAILED+=("aarch64-apple-darwin/(needs a Mac runner)")
    FAILED+=("x86_64-apple-darwin/(needs a Mac runner)")
fi

# 4. Linux aarch64 — only with --all and an aarch64 linker.
if [ "${1:-}" = "--all" ]; then
    if command -v aarch64-linux-gnu-gcc >/dev/null 2>&1; then
        if rustup target list --installed 2>/dev/null | grep -qx "aarch64-unknown-linux-gnu"; then
            build_bins_for_target "aarch64-unknown-linux-gnu" "Linux aarch64"
        else
            echo "--- Linux aarch64: target not installed (rustup target add aarch64-unknown-linux-gnu)"
            FAILED+=("aarch64-unknown-linux-gnu/(target not installed)")
        fi
    else
        echo "--- Linux aarch64: NOT BUILT HERE (no aarch64-linux-gnu-gcc cross-linker)"
        FAILED+=("aarch64-unknown-linux-gnu/(no cross-linker)")
    fi
fi

# Checksums for what was actually built. Host binaries live in
# target/release/; cross-built ones in target/<triple>/release/.
SUMS="$ROOT/target/release/SHA256SUMS.txt"
: > "$SUMS"
for entry in "${BUILT[@]}"; do
    target="${entry%%/*}"
    bin="${entry##*/}"
    if [ "$target" = "$HOST_TARGET" ]; then
        path="$ROOT/target/release/$bin"
    else
        path="$ROOT/target/$target/release/$bin"
    fi
    if [ -f "$path" ]; then
        (cd "$(dirname "$path")" && sha256sum "$(basename "$path")") >> "$SUMS"
    fi
done

echo
echo "=== Release build summary ==="
echo "Built here:"
if [ "${#BUILT[@]}" -eq 0 ]; then
    echo "  (none)"
else
    printf '  - %s\n' "${BUILT[@]}"
fi
echo "Not built here (needs a CI/maintainer build on that OS):"
if [ "${#FAILED[@]}" -eq 0 ]; then
    echo "  (none)"
else
    printf '  - %s\n' "${FAILED[@]}"
fi
echo "Checksums: $SUMS"
echo

if [ "${#FAILED[@]}" -gt 0 ]; then
    # A missing cross-platform binary is expected on a single-OS
    # machine, not a failure of the host build — but the script
    # still exits non-zero so CI does not mistake a partial
    # build for a complete release. The host binaries above are
    # real and usable.
    echo "NOTE: this machine cannot produce every platform binary."
    echo "See RELEASE.md for which runners build the rest."
    exit 1
fi
exit 0
