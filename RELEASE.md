# ACM-twin v0.1.0 — Release notes

A free, full, working application you run on your own devices: a
personal AI identity ("Cognitive Twin") for the devices you own,
with local-first private routing between them. No account, no
cloud, no API key. See `GETTING_STARTED.md` for the 10-minute
guide; this file is the install and build story.

## What ships in the release

| Binary | What it is |
|---|---|
| `acm-setup` | First-run setup: creates your Twin, stores its keys, walks you through pairing a second device. Run this first. |
| `node` | The Twin node: `listen` / `send` tasks between your devices, `sync-*` memory sync, `a2a-*` Agent Card exchanges, `mcp-serve` MCP server, `ui` local web app. |
| `twin`, `demo`, `bench`, `acm-node` | Developer tools and demos built alongside (Twin export demo, 22-step demo, benchmarks, Phase 0 demo). Not needed to run the app. |

No model is bundled with, or downloaded by, the release. The
assistant runs on a model you download yourself once — see
`acm-ai/MODEL.md`. With no model installed, UI chat is refused
with the one command that installs it, while reminders, memory
search and routing still work (they need no model). The
command-line task loop (`node send`) answers with the built-in
local backend with no model — a deterministic summary, good
enough to prove routing works, not a real AI answer.

## Install

### From GitHub Releases (recommended, once published)

CI builds one archive per OS (see "How the binaries are built"
below). Download the one for your OS, check it against
`SHA256SUMS.txt` in the same release, unpack it, and put the
binaries somewhere on your `PATH`:

**Linux** (x86_64):

```sh
tar -xzf acm-twin-v0.1.0-linux-x86_64.tar.gz
mkdir -p ~/.local/bin
cp acm-setup node ~/.local/bin/
# ~/.local/bin is on PATH on most distributions; if not, add:
# export PATH="$HOME/.local/bin:$PATH"
```

**macOS** (Apple Silicon and Intel):

```sh
tar -xzf acm-twin-v0.1.0-macos-<arch>.tar.gz
mkdir -p ~/bin
cp acm-setup node ~/bin/
# Add ~/bin to your PATH if it is not there already.
```

macOS may refuse to run a downloaded binary the first time
("cannot be opened because the developer cannot be verified").
That is Gatekeeper: the release is not code-signed or
notarised yet. To run it anyway, right-click (Control-click)
the binary in Finder and choose Open, or run
`xattr -d com.apple.quarantine acm-setup node` in the folder
you unpacked them into.

**Windows** (x86_64):

1. Download `acm-twin-v0.1.0-windows-x86_64.zip` and unpack it.
2. Put the folder somewhere permanent, for example
   `%LOCALAPPDATA%\Programs\acm-twin`.
3. Add that folder to your `PATH` (Settings → System → About →
   Advanced system settings → Environment Variables), or run the
   binaries from that folder directly.
4. In PowerShell, verify the download first:
   `Get-FileHash acm-setup.exe -Algorithm SHA256` against
   `SHA256SUMS.txt` in the release.

### From source

Needs a stable Rust toolchain (`rustup` default) and `cargo`.
No other build tools are required for the host build.

```sh
git clone <repo-url> acm-twin
cd acm-twin
cargo build --release --features acm-ai/mistral
# Binaries: target/release/acm-setup, target/release/node, …
```

The `--features acm-ai/mistral` flag is what lets the shipped
app run its default model in-process. Without it the app starts,
but UI chat refuses every turn even with a model installed —
the binary cannot load one.

Or run the wrapper, which builds each binary, writes
checksums, and prints what was actually produced:

```sh
./scripts/build-release.sh          # Linux / macOS
.\scripts\build-release.ps1         # Windows (PowerShell)
```

## First run

```sh
acm-setup
```

It creates your Twin (Ed25519 identity), stores the keys in
your OS keychain — macOS Keychain, Windows Credential Manager,
Linux Secret Service — or in an encrypted file protected by a
passphrase you choose, where no keychain exists. Then it walks
you through pairing a second device. Safe to re-run: an existing
Twin is never overwritten. Full guide: `GETTING_STARTED.md`.

## How the binaries are built (honest version)

The release profile (`[profile.release]` in the workspace
`Cargo.toml`) is `opt-level = 3`, symbols stripped, no LTO
(LTO is off on purpose: the iroh / mistral.rs trees make fat
LTO very slow for little gain at this size).

**What was actually built on the release machine, 7 December
2026** (Linux x86_64, `rustc 1.100.1`, `cargo build --release
--features acm-ai/mistral`, via `scripts/build-release.sh`):

| Platform | Built here? |
|---|---|
| Linux x86_64 | Yes — `target/release/acm-setup`, `node`, `twin`, `demo`, `bench`, `acm-node`. Verified by running them (see below). |
| Windows x86_64 | No — this machine has no MinGW cross-linker (`x86_64-w64-mingw32-gcc` not installed) and no MSVC. |
| macOS (Apple Silicon / Intel) | No — there is no macOS SDK on Linux. |
| Linux aarch64 | No — no `aarch64-linux-gnu-gcc` cross-linker here. |

Nothing above is faked: a platform is listed as built only
when its binary was produced by a real build on a real machine.
Windows and macOS binaries are built by CI, not here.

**CI** (`.github/workflows/release.yml`) builds natively on
three runners — `ubuntu-latest`, `windows-latest`,
`macos-latest` — runs `cargo build --release --features
acm-ai/mistral`, and uploads one archive per OS plus
`SHA256SUMS.txt`. A maintainer build on that OS is the same
thing by hand: check out the repo on the machine and run
`cargo build --release --features acm-ai/mistral` (or the
wrapper script for that OS). Cross-compiling from Linux is
possible for Windows with MinGW (`rustup target add
x86_64-pc-windows-gnu` plus `x86_64-w64-mingw32-gcc`) and for
Linux aarch64 with `aarch64-linux-gnu-gcc`; macOS cannot be
cross-built from Linux — it needs a Mac.

## Verification done for this release

On the Linux x86_64 release machine, 7 December 2026:

- `cargo build --release --features acm-ai/mistral` (via
  `scripts/build-release.sh`) produced all six binaries;
  SHA-256 checksums are in `target/release/SHA256SUMS.txt`.
  The build took ~34 minutes on this machine (the mistral.rs
  dependency tree compiles in release mode); the script exits
  1 by design because Windows/macOS cannot be built here —
  the Linux host binaries were all produced first.
- `target/release/acm-setup --help` runs and prints usage;
  `target/release/node` prints its command list;
  `target/release/demo` completes all 22 steps.
- Release UI smoke test, against the release `node` binary:
  `acm-setup` created a Twin and exported its node key; the
  release `node ui` ran as that same Twin id; `/api/status`
  named the backend, `/api/chat` answered a turn, recorded a
  signed turn summary, and recalled it on the next turn
  (past summary containing the fact, and the reminder and
  routing tools both fired); `/api/reminders` merged the
  chat-created Twin Memory reminder with page reminders;
  `/api/memory` listed the entries; chat history survived a
  restart (12 messages, 7 entries, 6 summaries). A second
  instance with no model installed refused chat with
  `ok: false`, `error_kind: "no_model"` and the full fix
  (`bash scripts/download-model.sh`), while the reminder tool
  still worked.
- Two fixes landed after these release binaries were built
  (reminder intent with a lead-in; canonical-JSON key sort),
  verified by the test suites — re-run
  `scripts/build-release.sh` before cutting the release.
- `acm-setup --yes --data-dir <temp dir>` (with
  `$ACM_SETUP_PASSPHRASE` set) created a Twin in the
  encrypted-file fallback, wrote its signed manifest and state,
  and a second run reported "already set up" without changing
  anything (key-file checksum verified identical before/after).
  `acm-setup status` reported `manifest signature: OK` and
  `keys in encrypted file: unlocked OK`.
- `acm-setup pair` (driven through a pty): the 6-digit code was
  shown, typed back, confirmed, and the signed-handshake check
  passed, including the negative check (a different key's
  handshake correctly rejected).
- Break-and-repair on the release binary: a wrong passphrase
  and a byte-flipped key file both report `NOT UNLOCKABLE`
  (never a garbled Twin); restoring the backup file makes the
  same Twin load again.
- Node bridge: `acm-setup --export-node-key` on an existing
  Twin writes a mode-0600 `twin.key`, and `node a2a-card` with
  `ACM_TWIN_KEY` set prints an Agent Card whose endpoint id is
  the same Twin id setup created — the node runs as setup's
  Twin. (Found and fixed during verification: the export flag
  was first silently ignored on a re-run, so the node created a
  different Twin. Regression test added.)
- Setup unit tests: 11 tests, all passing (re-run safety, wrong
  passphrase, tampered-file break-and-repair, corrupt state,
  orphaned key file, pairing code + handshake, node-key export
  round-trip, re-run export, data-dir overrides). The workspace
  suite is 363 tests passing at v0.1.0 (140 acm-ai, 52 acm-core,
  13 acm-net, 53 acm-node, 105 acm-twin); `cargo test -p acm-ai
  --features mistral` gives 145 in acm-ai, and
  `cargo test --all-features` gives 368, green. `cargo fmt` and
  `cargo clippy --workspace --all-targets` are clean.

**Still unproven — read before you trust it:**

- Windows and macOS binaries: never built or run anywhere yet.
  They are documented-only until CI runs (or a maintainer
  builds them on that OS).
- Two real machines: the pairing walkthrough in `acm-setup`
  rehearses the 6-digit code and the signed handshake locally;
  a live two-device pairing over iroh has not run in this
  sandbox (UDP is blocked here). Run it on two real machines
  on the same LAN.
- The OS keychain path: the keychain storage code is exercised
  by tests that skip cleanly where no keychain exists. On this
  headless Linux machine the encrypted-file fallback is what
  actually ran. Keychain storage on macOS / Windows / desktop
  Linux is unproven until run there.
- Interim bridge: the `node` binary in v0.1.0 still reads its
  key from a `twin.key` file and cannot read the keychain yet,
  so `acm-setup --export-node-key` exists to let the node use
  the same Twin. That file holds private keys in the clear —
  keep it on the machine, never share it. A future release
  removes the need for it once the node loads keys from the
  keychain.
- Biometric unlock is OS-gated only (`acm-twin::keychain`),
  with no platform implementation in this build — see the
  keychain module docs. There is no face-recognition code,
  templates or embeddings anywhere in this repo, by design.
