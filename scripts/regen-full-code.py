#!/usr/bin/env python3
"""Regenerate FULL_CODE.md: every Rust file in the project, in one
copy-paste document, plus the Cargo.toml files at the end.

Usage (from the repo root):
    python3 scripts/regen-full-code.py

Re-run after any code change; the header counts files and lines from
the tree itself. The test counts below are the last fully verified
numbers — update them when the suite changes (run
`cargo test --workspace` and `cargo test -p acm-ai --features mistral`).

Files included: every *.rs under acm-ai/src, acm-core/src,
acm-net/src, acm-node/src, acm-node/tests, acm-twin/src, sorted.
Excluded: target/, aura/, willcraft/, skills/ (not Rust workspace
code), and anything outside those six roots.
"""

import subprocess
import sys
from pathlib import Path

# Last fully verified suite (update after a full run):
TOTAL_TESTS = 363
MISTRAL_EXTRA = 5  # `cargo test -p acm-ai --features mistral` adds this many

ROOT = Path(__file__).resolve().parent.parent
RS_ROOTS = [
    "acm-ai/src",
    "acm-core/src",
    "acm-net/src",
    "acm-node/src",
    "acm-node/tests",
    "acm-twin/src",
]
TOMLS = [
    "Cargo.toml",
    "acm-ai/Cargo.toml",
    "acm-core/Cargo.toml",
    "acm-net/Cargo.toml",
    "acm-node/Cargo.toml",
    "acm-twin/Cargo.toml",
]
OUT = ROOT / "FULL_CODE.md"


def git_describe() -> str:
    try:
        out = subprocess.run(
            ["git", "log", "--oneline", "-1"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        dirty = subprocess.run(
            ["git", "status", "--porcelain"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        return out + (" (plus uncommitted changes)" if dirty else "")
    except Exception:
        return "see git log"


def main() -> int:
    rs_files = sorted(
        p
        for root in RS_ROOTS
        for p in (ROOT / root).rglob("*.rs")
    )
    total_lines = sum(
        len((ROOT / p).read_text(errors="replace").splitlines())
        for p in rs_files
    )

    folders = sorted({str(p.relative_to(ROOT).parent) for p in rs_files})
    lines = []
    lines.append("# ACM-twin — Full Rust code, one file")
    lines.append("")
    lines.append("Every Rust file in the project, in one copy-paste document.")
    lines.append("")
    lines.append(
        f"{total_lines} lines across {len(rs_files)} files, "
        f"plus the {len(TOMLS)} `Cargo.toml` files at the end."
    )
    lines.append("")
    lines.append(
        "Latest commit at the time this file was generated: "
        f"{git_describe()}."
    )
    lines.append("")
    lines.append("## How to use this file")
    lines.append("")
    lines.append(
        "1. Create the folders: "
        + ", ".join(f"`{f}`" for f in folders)
        + "."
    )
    lines.append("")
    lines.append("2. For each section below, copy the code between the ```rust fences")
    lines.append("   into the file named in the heading.")
    lines.append("")
    lines.append("3. Copy each `Cargo.toml` section into the matching path.")
    lines.append("")
    lines.append(
        f"4. Run `cargo test` — {TOTAL_TESTS} tests should pass\n"
        f"   (`cargo test -p acm-ai --features mistral` adds {MISTRAL_EXTRA} more)."
    )
    lines.append("")
    lines.append("Or clone the repo instead — the files are already laid out there:")
    lines.append("`git clone https://github.com/davieboy197/ACM-twin.git`")
    lines.append("")
    lines.append("The Twin's exported file contains private keys in plain JSON —")
    lines.append("use `EncryptedTwinExport` (Argon2id + XChaCha20-Poly1305) for real use,")
    lines.append("or the OS keychain (`acm-twin/src/keychain.rs`).")
    lines.append("The Ollama backend needs Ollama running locally with a model pulled")
    lines.append("(`ollama pull qwen2.5:1.5b`); the local backend needs nothing.")
    lines.append("The mistral.rs backend is behind the `mistral` feature and needs a")
    lines.append("model directory on disk; no model has been run through it here.")
    lines.append("The `node` binary is the real two-machine program (iroh, relays off);")
    lines.append("it needs UDP, which this sandbox blocks, so no live two-machine test")
    lines.append("has run here yet.")
    lines.append("")

    for path in rs_files:
        rel = path.relative_to(ROOT)
        lines.append("")
        lines.append(f"## `{rel}`")
        lines.append("")
        lines.append("```rust")
        lines.append((ROOT / path).read_text(errors="replace").rstrip("\n"))
        lines.append("```")

    for toml in TOMLS:
        lines.append("")
        lines.append(f"## `{toml}`")
        lines.append("")
        lines.append("```toml")
        lines.append((ROOT / toml).read_text(errors="replace").rstrip("\n"))
        lines.append("```")

    lines.append("")
    OUT.write_text("\n".join(lines))
    print(f"wrote {OUT}: {len(rs_files)} files, {total_lines} lines")
    return 0


if __name__ == "__main__":
    sys.exit(main())
