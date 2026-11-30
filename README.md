# ACM-twin

[![CI](https://github.com/davieboy197/ACM-twin/actions/workflows/ci.yml/badge.svg)](https://github.com/davieboy197/ACM-twin/actions/workflows/ci.yml)

**Your AI identity, signed and recoverable, that moves between the
devices you own — private work never leaves a device you haven't
paired.**

A narrow, working slice of the Ambient Cognitive Mesh. Not the full
ACM spec. A seed, not a product: take it, run it, argue with it,
steal the pieces that work.

**One project now:** this repo is also home to AURA (Python —
your DNA and memory, in `aura/`) and WillCraft Global (Flutter —
your will, in `willcraft/`). The Twin is who you are, AURA is
what you know, WillCraft is what your family can access when
you depart. See `ONE_PROJECT.md` for the full story.

## What it does

- Device identity with Ed25519 keys
- Signed capability advertisements, with tamper detection
- A routing function that refuses to send private tasks to untrusted devices
- **Cognitive Twin (`acm-twin`, see `COGNITIVE_TWIN.md`):** Twin identity
  (Ed25519, ID = hex of public key), profile, versioned context with
  conflict reporting on merge, signed paired-device list, signed
  manifest, JSON export/import for migration, and recovery-key
  reissue of a new Twin after the main key is lost
- A passing test suite (`cargo test`) — 54 tests
- **Pairing, integrated from OpenDrop / TentaFlow:** a 6-digit code
  both sides confirm within 60 seconds, then a signed handshake
  proving the other device holds its key
- **Encrypted Twin export, integrated from colorful:** Argon2id +
  XChaCha20-Poly1305, so no private key leaves in the clear
- **mDNS discovery, integrated from exo / TentaFlow:** advertise and
  browse for ACM nodes on the LAN (`_acm-twin._tcp`)
- **Self-resolving execution (`acm-core/src/self_resolve.rs`):**
  when a device dies mid-task — sleeps, drops Wi-Fi, is killed —
  the mesh notices, excludes that device, and resumes the same
  task on another eligible device on its own. A private task is
  never re-routed to an untrusted device; if no paired device is
  left it is held and escalated, not leaked. It stops after 3
  attempts instead of retrying forever. This is the problem no
  other mesh in our survey closes end-to-end: TentaFlow falls back
  to a bigger device at routing time, OpenDrop re-pairs a device
  that is found again — neither resumes a stranded task, preserves
  its context, and recovers its Twin without a human.
- **Retry and continue on wake-up:** every task carries a
  checkpoint (steps done, percent complete) that lives with the
  task, not only on the device that died. When that device wakes
  up and calls back in, it continues from the checkpoint — 6 of
  10 steps done means step 7, not step 1. If the task already
  resumed elsewhere, the woken device does not steal it or
  duplicate it; if it already finished, nothing happens; if the
  woken device is untrusted and the task is private, it is not
  eligible.

## Who does what inside this project

- **acm-core — the rules:** device identity, signed capabilities,
  routing (private tasks never go to untrusted devices), pairing
  code and signed handshake.
- **acm-twin — the identity:** the Twin itself — ID from the public
  key, profile, versioned context, signed manifest, paired-device
  list, recovery-key reissue, encrypted export.
- **acm-net — the networking:** Phase 1 discovery and pairing —
  mDNS on the LAN, and the pairing session tying code + handshake
  together.
- **acm-ai — the AI:** Phase 2, the first real workload. A small
  pluggable backend trait (`generate` / `embed`), a built-in
  local backend that needs no model, and an Ollama backend for a
  real local model. An AI task is routed by the Twin *before* any
  prompt is sent — a private prompt never goes to an untrusted
  device, even if it has the bigger model.
- **acm-node — the runner:** the program you actually run. It puts
  the others together — `cargo run` for the node, `demo` for
  the full two-device story, `bench` for the timings.
- **People:** davieboy197 owns the idea and the repo. The code was
  built with Guy, an AI assistant. Ideas were borrowed, with credit
  in `INTEGRATION.md`, from OpenDrop, TentaFlow, exo, colorful,
  candle-fl, Burn and Flower — they do not work on this project,
  their patterns fed into it.

## What it does NOT do

- No TLS, no two-device exchange over the network yet. mDNS
  discovery and pairing are in; the actual paired connection is
  Phase 1.
- AI is a gate in front of a local model, not a model itself.
  The local backend summarises and embeds deterministically for
  tests and demos; the Ollama backend needs Ollama running
  locally with a model pulled (`ollama pull qwen2.5:1.5b`).
  No cloud AI, no API key, no RAG yet.
- No encryption of payloads, FHE, ZK proofs, BFT consensus, or CRDTs.
- No key storage. Keys live in memory and are lost on exit. Use the OS keychain before relying on this.

## Run it

```bash
cargo test
cargo run -p acm-node
cargo run -p acm-node --bin demo    # two-device Twin scenario, end to end
cargo run --release -p acm-node --bin bench   # measured timings
```

See `RESEARCH.md` for the invariants, measured benchmarks,
threat model, and open questions — written for researchers, with
everything checkable in this repo. See `THINK_TANK.md` for five
next projects that build on this one — Twin Memory, Mesh LLM
Private Edition, Home Mesh Storage, a Twin Skill, and a Dormant
Harvester — each with its problem, narrow first slice, and hard
part. `FULL_CODE.md` is the whole Rust code in one copy-paste
file — all 15 source files plus the `Cargo.toml` files, with the
path for each one. See `INTEGRATION.md` for what
was borrowed from other projects (OpenDrop / TentaFlow pairing,
exo mDNS discovery, colorful encrypted export, candle-fl / Burn /
Flower for Phase 2) and what is still original. CI runs fmt, clippy, tests,
and the demo on every push.
