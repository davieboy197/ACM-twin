# ACM-twin

[![CI](https://github.com/davieboy197/ACM-twin/actions/workflows/ci.yml/badge.svg)](https://github.com/davieboy197/ACM-twin/actions/workflows/ci.yml)

**Your personal AI, private, on your devices.**

An AI that knows you, remembers you, and runs on your own
devices — private work never leaves a device you haven't paired.
No cloud, no API key, no account. That is the product. The Twin
and the mesh are how it works, underneath.

A narrow, working slice of the Ambient Cognitive Mesh. Not the full
ACM spec. A seed, not a product: take it, run it, argue with it,
steal the pieces that work.

## What a normal person gets

- **An AI that knows you.** Your Twin is your identity — signed,
  recoverable, moving between the devices you own.
- **An AI that remembers you.** Conversation history plus a
  memory store: tell it something once, ask about it later,
  and it retrieves what you told it (RAG, local, in-memory).
- **An AI that runs on your devices.** A real local model
  through Ollama (`qwen2.5:1.5b` by default, or a bigger one
  like `llama3:8b` if your machine can run it), or mistral.rs
  in-process (`mistral` feature, no server to install), or the
  built-in local backend for tests and demos.
- **An AI that keeps private work private.** A private prompt
  only ever runs on a paired device — even if an untrusted
  device has the bigger model. If no paired device is available,
  the task is held, not leaked.

The parts that make it work: the Cognitive Twin (`acm-twin`,
identity and trust), AURA (`aura/`, your DNA and memory),
the mesh (`acm-core` / `acm-net`, routing, pairing, discovery,
self-resolving tasks), and WillCraft Global (`willcraft/`,
your will, for when you depart). See `ONE_PROJECT.md` for
the full story.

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
- A passing test suite (`cargo test`) — 292 tests
- **A2A handshake (`acm-twin/src/a2a.rs`, A2A v1.0.0):** the
  Twin's Agent Card, derived from the signed manifest and
  signed by the Twin key (JWS/EdDSA). A peer verifies the card
  against the Twin id it already authenticated over iroh — no
  HTTPS, no API key, no central server. `node a2a-card` /
  `a2a-listen` / `a2a-send` are the node commands. The task
  exchange is proven in-process; a live two-machine exchange
  is still unproven.
- **MCP server (`acm-ai/src/mcp.rs`, protocol 2025-06-18):**
  the Twin as an MCP server over stdio — `twin_verify_identity`,
  `twin_route_task`, `twin_memory_read`, `twin_memory_write`,
  `twin_attest_presence` — every call passing the Twin gate
  first (signed identity proof, -32002 without one). Any MCP
  client can use the Twin locally, behind its own gate. The
  server in `acm-ai` is unsigned by design (no Ed25519 there);
  `acm-node/src/bin/mcp_wiring.rs` wires in the real signed
  Twin Memory store and the real attestation verifier, and
  `node mcp-serve` runs it over stdio.
- **Memory summarisation (`acm-ai/src/summarise.rs`):** a
  finished assistant turn is compressed into a signed Twin
  Memory entry — summary plus key facts, versioned and signed
  by the Twin, merged through the normal trust rules. Conflicts
  are reported, never silently overwritten.
- **GPU capability + home workload routing
  (`acm-core/src/capability.rs`, `acm-core/src/task.rs`):**
  devices advertise CPU, GPU and memory inside the signed
  manifest; model work prefers GPU-bearing devices, background
  work does not care about the GPU, and a Private task never
  leaves the home mesh for a bigger GPU on an untrusted device.
  Twin Memory entries carry a locality tag (`OnDevice` /
  `Mesh`) and the outbound gate decides what may leave.
  Claims are self-reported — nothing here probes hardware or
  runs a model.
- **Twin keys in the OS keychain (`acm-twin/src/keychain.rs`):**
  the signing and recovery keys live in the OS keychain where
  one exists (macOS Keychain, Windows Credential Manager,
  Linux Secret Service), with the encrypted-file fallback
  (Argon2id + XChaCha20-Poly1305) for headless machines.
  Biometric unlock is a gate, not a matcher: the OS checks the
  owner and releases the key. The only implementation here is a
  `NoBiometrics` stub — no face or voice matching code exists
  in this repo, by design.
- **A real node program (`acm-node/src/bin/node.rs`, iroh):**
  `node listen` / `node send` make two machines find each
  other and pass a task over QUIC, with the Twin key as the
  endpoint identity and relays disabled (local-only). Pairing
  is per connection (6-digit code + signed handshake), and
  paired peers are remembered in `paired.json`.
- **Revocation (`acm-twin/src/revocation.rs`):** Twin-signed
  revocation entries carried as Twin Memory entries. A revoked
  device is pruned from the paired list and refused work — and
  replaying an old manifest does not un-revoke it.
- **Presence attestation (`acm-twin/src/attestation.rs`):** a
  paired device vouches for its own owner with a signed
  attestation ("verified locally at this time"). Only the
  attestation travels — no face or voice data ever leaves the
  device that captured it.
- **Twin Memory sync (`acm-twin/src/sync.rs`, Loro CRDT):**
  memory converges across a Twin's devices over the iroh
  transport, with the signed-entry trust rules on top and
  conflicts reported, not silently resolved. Experimental:
  proven in-process, not yet over a live connection.
- **Mistral backend (`acm-ai/src/mistral.rs`, `mistral` feature):**
  mistral.rs in-process inference as a second backend. Same
  contract as Ollama: no model available means
  `AiError::Unavailable`, never a silent fallback.
- **Twin Skill (`skills/twin/SKILL.md`):** an agent skill that
  lets a coding agent use the Twin — verify a manifest, route a
  private task, resume a task that died — backed by a small CLI,
  `twin verify` / `twin route` / `twin resume` / `twin wake-up`
  (`cargo build -p acm-node --bin twin`). The skill's examples
  are checked against the real code; its hard rules forbid the
  things that would leak private work.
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
  code and signed handshake, capability advertisement and
  workload routing (model work prefers GPU devices, background
  work does not).
- **acm-twin — the identity:** the Twin itself — ID from the public
  key, profile, versioned context, signed manifest, paired-device
  list, recovery-key reissue, encrypted export, OS keychain
  storage, signed revocation, presence attestation, Loro
  CRDT sync of Twin Memory, and the signed A2A Agent Card.
- **acm-net — the networking:** Phase 1 discovery and pairing —
  mDNS on the LAN, the pairing session tying code + handshake
  together, and the iroh transport: the Twin key is the endpoint
  identity, relays are disabled, and `node` is the program that
  runs tasks and syncs memory between two real machines.
- **acm-ai — the AI:** the full local assistant. A small
  pluggable backend trait (`generate` / `embed`), a built-in
  local backend that needs no model, an Ollama backend for a
  real local model (model configurable: `qwen2.5:1.5b` by default,
  `llama3:8b` for more capacity if the machine can run it), and
  a mistral.rs backend behind the `mistral` feature for
  in-process inference with no server to install.
  On top: multi-turn conversation history, an in-memory memory
  store with RAG retrieval by cosine similarity, and an
  `Assistant` that runs a turn end to end. An AI task is routed
  by the Twin *before* any prompt is sent — a private prompt
  never goes to an untrusted device, even if it has the bigger
  model. The Twin is also an MCP server (stdio, protocol
  2025-06-18) exposing verify, route, memory and attest as
  tools behind the Twin gate, and a finished turn can be
  compressed into a signed Twin Memory entry.
- **acm-node — the runner:** the program you actually run. It puts
  the others together — `cargo run` for the node, `demo` for
  the full two-device story, `bench` for the timings.
- **People:** davieboy197 owns the idea and the repo. The code was
  built with Guy, an AI assistant. Ideas were borrowed, with credit
  in `INTEGRATION.md`, from OpenDrop, TentaFlow, exo, colorful,
  candle-fl, Burn and Flower — they do not work on this project,
  their patterns fed into it.

## How this differs from OpenClaw — and what it is for

OpenClaw (395,805 stars, December 2026) is the biggest thing
in personal AI on GitHub right now, and it proves the idea this
repo is built on: an assistant you own, on your own machine,
meeting you in WhatsApp, Telegram, Discord and the rest. Its
shape is worth studying — one Gateway process per host, channel
adapters that normalise every messaging platform into one
internal message, an access policy that says no *before* the
model ever sees a message, sessions, skills, persistent memory.

What OpenClaw does not have is the part this repo builds: a
portable identity. Its Gateway is bound to one host — one
WhatsApp session per machine, one Telegram connection, one
config file. There is no signed identity that moves between
your devices, no mesh in which your devices trust each other
by key, no revocation when a device is lost, and no way for
two of your own assistants to prove who they are to each
other without an API key or a registry.

That is what the Twin is for. ACM-twin is the missing
identity layer for a personal assistant that meets you in
your chats: the Twin is who the assistant *is*, the mesh is
how its devices find and trust each other, and the MCP server
is how any MCP client — Claude, OpenClaw, or anything else
speaking MCP — can use the Twin locally, behind its own gate.
OpenClaw is the wave; the Twin is what lets the assistant in
that wave travel with you instead of living on one machine.

zeroclaw (33,706 stars, December 2026, Rust, Apache-2.0) is
the closest in spirit — "you own the agent, the data, the
machine" — and the clearest proof the Twin-plus-mesh gap is
still open: single-machine, no cross-device identity. See
`MARKET.md` for both, next to Linger.

## What it does NOT do

- The two-device exchange exists as the `node` binary (iroh,
  relays off), but no real two-machine test has run yet — this
  sandbox blocks UDP, and iroh is QUIC-over-UDP. The live tests
  are gated behind `ACM_NET_LIVE=1`; run them on real hardware.
  NAT behaviour with relays off is unproven, and mDNS is not yet
  wired to iroh addresses. The A2A task exchange is proven
  in-process only, and the `iroh://` Agent Card URL is an
  ACM-local deviation a stock HTTPS A2A client cannot dial.
- The MCP server inside `acm-ai` is unsigned by design (that
  crate has no Ed25519) and its default attestation verifier
  refuses by design. The real signed store and verifier are
  wired in by `acm-node/src/bin/mcp_wiring.rs` (`node
  mcp-serve`): memory written over MCP lands as a signed entry
  in `twin-memory.json`, and attestations are verified for real.
  Memory summarisation extracts facts with cue-word
  heuristics, not a model; a signature proves the Twin signed
  a summary, not that it is true.
- GPU capability claims are self-reported: a signature proves
  who claimed a GPU, not that the GPU exists. Nothing here
  probes hardware, runs a model, or moves work across a
  network. No 6G code exists — 6G is a future-direction note
  in `RESEARCH.md` only, with no timeline claimed.
- AI is the full assistant layer in front of a local model, not
  a model itself. The local backend summarises and embeds
  deterministically for tests and demos; the Ollama backend needs
  Ollama running locally with a model pulled
  (`ollama pull qwen2.5:1.5b`, or `llama3:8b` for more capacity);
  the mistral.rs backend needs a model directory on disk, and no
  model has been run through it here yet. No cloud AI, no API key.
  The assistant's memory can be saved to a local file and loaded
  back after a restart; Twin Memory syncs over the iroh transport
  via a Loro CRDT, but that path is experimental — proven
  in-process, not yet over a live connection — and the plain
  version-based merge stays the default. Capacity is limited by
  the model and the hardware it runs on: a small local model is
  not a cloud model.
- No encryption of task payloads beyond the QUIC transport, no
  FHE, no ZK proofs, no BFT consensus.
- The `node` key file (`twin.key`) still holds private keys in the
  clear, like the Phase 0 export — the keychain module is the
  storage to use; the key file is a prototype store. The biometric
  gate is a stub here: no biometric hardware exists in this
  sandbox, and no real OS-gated unlock has been proven.

## Run it

```bash
cargo test
cargo run -p acm-node
cargo run -p acm-node --bin demo    # two-device Twin scenario, end to end
cargo run --release -p acm-node --bin bench   # measured timings
# Two real machines (needs UDP; run on real hardware, not this sandbox):
cargo run -p acm-node --bin node -- listen        # prints its endpoint id
cargo run -p acm-node --bin node -- send <endpoint-id> <socket-addr> <task>
cargo run -p acm-node --bin node -- sync-listen   # Twin Memory sync, paired peers only
cargo run -p acm-node --bin node -- sync-send <endpoint-id> <socket-addr>
```

See `RESEARCH.md` for the invariants, measured benchmarks,
threat model, and open questions — written for researchers, with
everything checkable in this repo. See `THINK_TANK.md` for five
next projects that build on this one — Twin Memory, Mesh LLM
Private Edition, Home Mesh Storage, a Twin Skill, and a Dormant
Harvester — each with its problem, narrow first slice, and hard
part. `FULL_CODE.md` is the whole Rust code in one copy-paste
file — all 35 source files plus the `Cargo.toml` files, with the
path for each one. See `INTEGRATION.md` for what
was borrowed from other projects (OpenDrop / TentaFlow pairing,
exo mDNS discovery, colorful encrypted export, candle-fl / Burn /
Flower for Phase 2, iroh transport, keyring keychain, Loro CRDT
sync, mistral.rs inference) and what is still original. CI runs fmt, clippy, tests,
and the demo on every push.
