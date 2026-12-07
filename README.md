# ACM-twin — your personal AI, on your own devices

**A free, full, working app: an assistant that knows you, remembers you,
and runs on the devices you own. No cloud, no API key, no account.**

Your Twin is your identity — signed, recoverable, moving between the
devices you own. Private work never leaves a device you haven't paired.
What you tell it stays with you: chat history, memories and reminders
live on your machine, in a store signed by your Twin.

This is v0.1.0: a real, usable slice, not the whole vision. It chats,
remembers, sets reminders, routes work between your devices, pairs new
devices, syncs memory, and serves an MCP server and a signed Agent Card
for other local agents. It is honest about what it cannot do yet — see
[Honest limits](#honest-limits).

## Install

**From a release** (once published — see `RELEASE.md`): download the
archive for your OS, check it against `SHA256SUMS.txt`, unpack it, and
put `acm-setup` and `node` on your `PATH`.

**Or build from source** — needs a stable Rust toolchain:

```sh
git clone https://github.com/davieboy197/ACM-twin.git acm-twin
cd acm-twin
cargo build --release --features acm-ai/mistral
# Binaries are in target/release/
```

The `acm-ai/mistral` feature is what lets the shipped app run its
default model in-process. Without it the app starts, but chat refuses
every turn even with a model installed — the binary cannot load one.
A plain `cargo build` is fine for everything except running a model.

## 10-minute start

```sh
acm-setup            # creates your Twin, stores its keys (2 minutes)
node ui              # the app: http://127.0.0.1:8080
```

Then, for a real model (one command, once, from the repo folder):

```sh
bash scripts/download-model.sh    # Qwen3-0.6B, about 1.5 GB, checksum-verified
```

Restart `node ui` and chat. Until a model is installed, chat is
refused with that exact command — never answered as if a model were
there — while reminders, memory search and routing still work, because
those need no model.

Full walkthrough, including pairing a second device: `GETTING_STARTED.md`.

## What you get

- **Assistant** — chat with Twin, your assistant: warm, direct, honest.
  Conversation history persists across restarts, past chats are recalled
  from Twin Memory, and the reply names the backend that answered.
- **Remembers you** — tell it something once ("my favourite colour is
  blue"), ask later, and it retrieves it: local memory plus signed
  conversation summaries in Twin Memory. "What do you remember about
  me?" lists what it holds.
- **Does things** — three built-in tools, no model needed: set a
  reminder ("remind me to check the oven in 10 minutes" or "at 18:00"),
  search your memory ("search my memory for gardening"), route work to
  the best device ("which device should run this model summary?").
  Tool use is shown as activity lines in the chat.
- **Private by routing** — a private turn only ever runs on a paired
  device, even if an untrusted device has the bigger model. If no
  paired device is available, the task is refused, not leaked.
- **Your devices** — pair a second device with a 6-digit code and a
  signed handshake; send it tasks; revoke a lost one and it is refused
  work from then on, even if an old manifest is replayed.
- **Twin Memory** — signed, versioned entries that sync between your
  devices (Loro CRDT over iroh). Same-version conflicts are reported,
  never silently overwritten. Private entries never sync to an
  untrusted peer; on-device entries never leave the device.
- **Open to other agents** — your Twin as an MCP server (stdio,
  protocol 2025-06-18, five tools behind the Twin gate) and a signed
  A2A Agent Card other local agents can verify against your Twin id.

## Run it

```sh
acm-setup                  # create your Twin / check its status
node ui                    # the local web app (default http://127.0.0.1:8080)
node ui 9000               # another port
node listen                # wait for a paired device to send a task
node send <endpoint-id> <socket-addr> <task>
node mcp-serve             # Twin as an MCP server on stdio
node sync-listen / sync-send <endpoint-id> <socket-addr>   # sync Twin Memory
node a2a-card              # your Twin's signed Agent Card
cargo run -p acm-node --bin demo   # the whole story, end to end (22 steps)
```

## How it is put together

- **acm-core — the rules:** device identity, signed capabilities,
  routing (private tasks never go to untrusted devices), pairing
  codes and signed handshakes, capability and workload routing
  (model work prefers GPU devices, background work does not).
- **acm-twin — the identity:** the Twin itself — Ed25519 identity,
  profile, versioned context, signed manifest, paired-device list,
  recovery-key reissue, encrypted export, OS keychain storage,
  signed revocation, presence attestation, Loro CRDT sync of Twin
  Memory, and the signed A2A Agent Card.
- **acm-net — the networking:** mDNS discovery on the LAN, pairing
  sessions, and the iroh transport — the Twin key is the endpoint
  identity, relays disabled (local-only).
- **acm-ai — the AI:** the full local assistant in front of a local
  model. Backends: mistral.rs in-process (default, Qwen3-0.6B),
  Ollama on localhost (`qwen2.5:1.5b` by default), or the explicit
  local backend (deterministic summaries, for tests and demos only).
  On top: the `ChatSession` — persona, history, Twin Memory recall,
  reminders, memory search, device routing — and the MCP server.
- **acm-node — the runner:** the program you actually run — `node`,
  `acm-setup`, the local web UI, `demo`, `bench`.

AURA (Python — DNA and memory, in `aura/`) and WillCraft Global
(Flutter — your will, in `willcraft/`) share this repo; see
`ONE_PROJECT.md` for how the three fit together. `RESEARCH.md` has
the invariants, measured benchmarks, threat model and open questions.
`INTEGRATION.md` credits what was borrowed from other projects
(OpenDrop / TentaFlow pairing, exo mDNS discovery, colorful encrypted
export, keyring keychain, Loro CRDT sync, mistral.rs inference) and
what is original. `FULL_CODE.md` is the whole Rust code in one
copy-paste file — regenerate it with `scripts/regen-full-code.py`.

## How this differs from OpenClaw

OpenClaw is the biggest thing in personal AI on GitHub right now, and
it proves the idea this repo is built on: an assistant you own, on your
own machine, meeting you in WhatsApp, Telegram, Discord and the rest.
What OpenClaw does not have is the part this repo builds: a portable
identity. Its Gateway is bound to one host — one config file, one
machine. There is no signed identity that moves between your devices,
no mesh in which your devices trust each other by key, no revocation
when a device is lost, and no way for two of your own assistants to
prove who they are to each other without an API key or a registry.

That is what the Twin is for. ACM-twin is the missing identity layer
for a personal assistant that travels with you instead of living on one
machine. See `MARKET.md` for the neighbours (Linger, zeroclaw) and
where the gap still stands.

## Honest limits

- **No model, no chat.** The default model is installed once by you
  (`bash scripts/download-model.sh`); nothing downloads it for you.
  Without it, chat is refused with the fix, and the tools still work.
  A 0.6B model is small: good at short, concrete tasks, not at long
  reasoning or broad world knowledge. That is a property of the model,
  not a bug.
- **Two real machines are unproven here.** The two-device exchange,
  live pairing, Twin Memory sync over a live connection and phone
  access over the LAN are built and test-covered in-process, but no
  live two-machine run has happened in the sandbox this release was
  built in (it blocks UDP, and iroh is QUIC-over-UDP). The live tests
  are gated behind `ACM_NET_LIVE=1`; run them on real hardware.
- **Windows and macOS binaries** are built by CI
  (`.github/workflows/release.yml`); no release has been published
  from it yet. Linux x86_64 is the binary built and run here.
- **GPU claims are self-reported.** A signature proves who claimed a
  GPU, not that the GPU exists. Nothing here probes hardware or runs
  a model on a GPU yet; no GPU exists in this sandbox. No 6G code
  exists — 6G is a future-direction note in `RESEARCH.md` only.
- **No model has been run through mistral.rs here yet.** The backend,
  the download script and the config are verified; an actual model run
  needs a downloaded model and a machine to run it on.
- **The `node` key file (`twin.key`) still holds private keys in the
  clear.** `acm-setup` stores keys in the OS keychain (or an encrypted
  file) and can export the node key file on request; the node itself
  does not read the keychain yet. The keychain path is unproven on
  real macOS / Windows / desktop-Linux hardware in this release.
- **Reminders do not wake the machine.** Due reminders are surfaced
  when you talk to the assistant and listed in the UI; there is no
  background daemon and no OS notification in this build.
- **Memory summarisation extracts facts with cue-word heuristics,**
  not a model; a signature proves the Twin signed a summary, not
  that it is true. Twin Memory sync is proven in-process, not yet
  over a live connection; the plain version-based merge stays the
  default.
- **No encryption of task payloads beyond the QUIC transport,** no
  FHE, no ZK proofs, no BFT consensus. The biometric gate is a stub
  here: no biometric hardware exists in this sandbox, and no real
  OS-gated unlock has been proven. There is no face-recognition code,
  templates or embeddings anywhere in this repo, by design.

## For developers

```sh
cargo test --workspace                    # full suite
cargo test -p acm-ai --features mistral   # plus the mistral.rs backend
cargo test --all-features
cargo fmt --check && cargo clippy --workspace --all-targets
cargo run -p acm-node --bin demo          # 22-step end-to-end demo
```

CI runs fmt, clippy, tests and the demo on every push.
