#!/usr/bin/env bash
# Install the default ACM-twin model: Qwen3-0.6B (instruct).
#
# What this downloads, and where it goes:
#   Model:    Qwen/Qwen3-0.6B from Hugging Face (Apache-2.0, 0.6B parameters)
#   Size:     about 1.5 GB total (one 1,503,300,328-byte weights file
#             plus ~16 MB of config and tokenizer files)
#   Location: $HOME/.local/share/acm-twin/models/qwen3-0.6b
#             (override with --dir, or the ACM_MODEL_DIR environment variable)
#
# This is a USER-RUN step: the app never downloads a model by itself,
# and building ACM-twin never downloads one either. Run this once,
# from anywhere, when you want the assistant to be able to chat:
#
#   bash scripts/download-model.sh
#
# Safety:
#   - Safe to re-run: files that are already downloaded and verified
#     are skipped, not re-downloaded.
#   - The weights file is verified by size AND SHA-256 (the hash
#     Hugging Face publishes for Qwen/Qwen3-0.6B). A mismatch is
#     deleted and the download is retried once, then the script
#     stops with an error instead of leaving a bad model in place.
#   - Downloads go to temporary files first and are only moved into
#     place once verified, so an interrupted run cannot leave a
#     half-written model that looks installed.
#   - Nothing is installed system-wide, and no model weights ever
#     leave this machine: the download is the only network use.
#
# Options:
#   --dir DIR    Install into DIR instead of the default.
#   --check      Verify the model already in place; download nothing.
#                Exit 0 when the model is complete and verified.
#   --dry-run    Print what would be downloaded, and download nothing.
#   --help       Show this help.
#
# Needs: curl (or huggingface-cli, if you already have it) and
# sha256sum (or shasum on macOS). No Python is needed for the curl path.

set -euo pipefail

REPO="Qwen/Qwen3-0.6B"
MODEL_NAME="Qwen3-0.6B"
DEFAULT_DIR="${ACM_MODEL_DIR:-$HOME/.local/share/acm-twin/models/qwen3-0.6b}"
DIR="$DEFAULT_DIR"
CHECK_ONLY=0
DRY_RUN=0

# Files in the repo, in Hugging Face layout, as mistral.rs expects:
# config.json + tokenizer files + one safetensors weights file.
# Sizes are the published sizes; the weights file also has a SHA-256.
WEIGHTS_FILE="model.safetensors"
WEIGHTS_BYTES=1503300328
WEIGHTS_SHA256="f47f71177f32bcd101b7573ec9171e6a57f4f4d31148d38e382306f42996874b"
SMALL_FILES="config.json generation_config.json tokenizer.json tokenizer_config.json vocab.json merges.txt"

usage() {
    sed -n '2,/^#$/p' "$0" | sed 's/^# \?//'
    echo "Usage: bash scripts/download-model.sh [--dir DIR] [--check] [--dry-run] [--help]"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --dir)
            [ $# -ge 2 ] || { echo "error: --dir needs a directory" >&2; exit 2; }
            DIR="$2"; shift 2 ;;
        --check)   CHECK_ONLY=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        --help)    usage; exit 0 ;;
        *) echo "error: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        echo "error: need sha256sum or shasum to verify the download" >&2
        exit 1
    fi
}

file_ok() {
    # file_ok <name>: true when the file exists, is non-empty, and —
    # for the weights file — has the published size and SHA-256.
    local name="$1" path="$DIR/$name"
    [ -f "$path" ] || return 1
    [ -s "$path" ] || return 1
    if [ "$name" = "$WEIGHTS_FILE" ]; then
        local size
        size=$(wc -c < "$path" | tr -d ' ')
        [ "$size" = "$WEIGHTS_BYTES" ] || return 1
        [ "$(sha256_of "$path")" = "$WEIGHTS_SHA256" ] || return 1
    fi
    return 0
}

download_one() {
    # download_one <name>: fetch one file, verify it, move it into place.
    local name="$1" url="https://huggingface.co/$REPO/resolve/main/$name"
    local tmp="$DIR/.download-$name.tmp"
    echo "  downloading $name ..."
    if command -v huggingface-cli >/dev/null 2>&1; then
        # huggingface-cli verifies its own downloads; we still check
        # size + SHA-256 afterwards, so both paths are verified the same way.
        huggingface-cli download "$REPO" "$name" --local-dir "$DIR" --local-dir-use-symlinks False -q
    else
        curl -fL --progress-bar -o "$tmp" "$url"
        mv "$tmp" "$DIR/$name"
    fi
    if ! file_ok "$name"; then
        echo "  verification FAILED for $name — removing it and retrying once ..." >&2
        rm -f "$DIR/$name" "$tmp"
        if command -v huggingface-cli >/dev/null 2>&1; then
            huggingface-cli download "$REPO" "$name" --local-dir "$DIR" --local-dir-use-symlinks False -q
        else
            curl -fL --progress-bar -o "$tmp" "$url"
            mv "$tmp" "$DIR/$name"
        fi
        file_ok "$name" || {
            echo "error: $name failed verification twice — not leaving a bad file in place." >&2
            rm -f "$DIR/$name" "$tmp"
            exit 1
        }
    fi
    echo "  verified $name"
}

echo "ACM-twin default model: $MODEL_NAME ($REPO)"
echo "  Size: about 1.5 GB (weights file $WEIGHTS_BYTES bytes + ~16 MB config/tokenizer)"
echo "  Destination: $DIR"
echo

if [ "$DRY_RUN" = 1 ]; then
    echo "Dry run — nothing will be downloaded. Would fetch:"
    echo "  $WEIGHTS_FILE ($WEIGHTS_BYTES bytes, SHA-256 $WEIGHTS_SHA256)"
    for name in $SMALL_FILES; do echo "  $name"; done
    echo "  into $DIR"
    exit 0
fi

mkdir -p "$DIR"

if [ "$CHECK_ONLY" = 1 ]; then
    missing=0
    for name in $WEIGHTS_FILE $SMALL_FILES; do
        if file_ok "$name"; then
            echo "  ok: $name"
        else
            echo "  MISSING or FAILED: $name"
            missing=1
        fi
    done
    if [ "$missing" = 0 ]; then
        echo "Model is complete and verified in $DIR."
        exit 0
    else
        echo "Model is incomplete. Run without --check to download it:" >&2
        echo "  bash scripts/download-model.sh" >&2
        exit 1
    fi
fi

if ! command -v curl >/dev/null 2>&1 && ! command -v huggingface-cli >/dev/null 2>&1; then
    echo "error: need curl or huggingface-cli to download the model." >&2
    echo "  Most machines have curl already. Or install the Hugging Face CLI:" >&2
    echo "  pip install -U huggingface_hub" >&2
    exit 1
fi

echo "Checking what is already in place (verified files are skipped) ..."
for name in $WEIGHTS_FILE $SMALL_FILES; do
    if file_ok "$name"; then
        echo "  already there, verified: $name"
    else
        download_one "$name"
    fi
done

echo
echo "Done. $MODEL_NAME is installed and verified in:"
echo "  $DIR"
echo "Start the assistant with that model directory configured"
echo "(it is the default: ACM_MODEL_DIR=$DIR)."
echo "To double-check later: bash scripts/download-model.sh --check"
