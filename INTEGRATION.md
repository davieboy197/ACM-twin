# Integration — what we took from other projects, and what we did not

This is not original work in a vacuum. The Twin is original; the
pairing, discovery, and encrypted export are deliberately borrowed
from projects that already solved those pieces well. Each one is
credited here, with what was taken, what was changed, and what was
left alone. All of them are Apache-2.0 / MIT licensed open source;
none of their code was copied verbatim — the patterns were
re-implemented in this codebase, in Rust, to fit the Twin.

## 1. Pairing — OpenDrop and TentaFlow

- **OpenDrop** — AJChaikovsky/OpenDrop
  https://github.com/AJChaikovsky/OpenDrop
  AirDrop-style file sharing, Rust + Tauri, no cloud. Devices find
  each other with mDNS, each device has an Ed25519 key, its ID is
  derived from the public key, and pairing shows the same 6-digit
  code on both screens — pairing only completes when both sides
  confirm within 60 seconds.
- **TentaFlow** — Slyb00ts/TentaFlow
  https://github.com/slyb00ts/tentaflow/blob/HEAD/README.md
  "Turn every device you own into one private AI mesh." Rust nodes,
  LAN discovery, 6-digit PIN pairing with Ed25519 verification —
  once two nodes are paired they trust each other.

**Taken, in `acm-core/src/pairing.rs` and `acm-net`:**
- 6-digit pairing code, OS randomness, 60-second validity,
  both sides must confirm the same code (`PairingCode::confirm`).
- Signed handshake: one side signs a fresh 32-byte nonce, the
  other verifies it against the claimed device ID / public key
  (`SignedHandshake::verify`).
- Stable device ID = hex of the public key. This was already in
  `acm-core` — OpenDrop confirmed it was the right choice, so it
  stayed.

**Changed:** OpenDrop pairs files, TentaFlow pairs models. Here
pairing gates *trust*: a paired device is the only kind that can
ever receive a private task, and the Twin's signed paired-device
list is what records that trust.

**Not taken:** TentaFlow's iroh / QUIC relay, or OpenDrop's Tauri
UI. Phase 1 is LAN-only; the relay is a later decision, not a
default.

## 2. Discovery — exo and TentaFlow

- **exo** — exo-explore/exo, via the research note in
  Zapdev-labs/oxidize
  https://github.com/zapdev-labs/oxidize/blob/HEAD/docs/research_exo_mesh_protocol.md
  Rust networking via rust-libp2p, mDNS for local peer discovery,
  GossipSub after discovery.
- **TentaFlow** (above): LAN discovery, then pairing.

**Taken, in `acm-net`:**
- mDNS service `_acm-twin._tcp.local.`, advertised with the device
  ID as a TXT property, browsed with a timeout
  (`register_twin_service`, `discover_twins`).
- The lighter `mdns-sd` crate directly, instead of the full
  libp2p stack — Phase 1 is two devices on a LAN, not a global mesh.

**Not taken:** libp2p, GossipSub, DHT, or a relay. Those are
Phase 1.5 decisions, to be made after two devices pair on a LAN.

**Known limit:** the sandbox this was built in blocks multicast
sockets, so the demo's mDNS step reports "not available in this
sandbox" there. On a real LAN it registers and discovers. The
pairing logic itself is fully tested without a network.

## 3. Encrypted export — colorful

- **colorful** — atvalerie/colorful
  https://github.com/atvalerie/colorful/blob/HEAD/docs/identity-and-pairing.md
  Identity root (Ed25519), device signing key (Ed25519), key-agreement
  key (X25519), recovery export as versioned JSON containing only
  KDF parameters, salt, nonce, and ciphertext, with Argon2id v1.3
  (64 MiB, 3 iterations, 1 lane) and XChaCha20-Poly1305 with a
  random 192-bit nonce. They state, honestly, that it has not had
  an independent security audit.

**Taken, in `acm-twin/src/export.rs`:**
- Exactly those parameters: Argon2id 64 MiB / 3 iter / 1 lane,
  XChaCha20-Poly1305, random 16-byte salt, random 24-byte nonce,
  versioned JSON with only kdf / salt / nonce / ciphertext.
- Wrong passphrase fails decryption (Poly1305 tag), tampered
  ciphertext fails decryption — both tested.

**Changed:** colorful exports an identity root + device secrets;
here the export is a `TwinExport` (both Twin private keys +
signed manifest). The passphrase is the weak point in both, and
it is stated as such in the code.

**This closes a hard limit:** the prototype used to say "exported
Twin files contain private keys in plain JSON". That is now only
true of the *unencrypted* `TwinExport::to_json`, which is kept
for tests and migration plumbing. The recommended path is
`EncryptedTwinExport`.

## 4. Running a model — candle-fl, Burn, Flower

- **candle-fl** — nfnt/candle-fl
  https://github.com/nfnt/candle-fl
  Federated learning in Rust with Candle, FedAvg, workers +
  coordinator over gRPC. Small, readable, proof-of-concept.
- **Burn** — tracel-ai/burn
  https://github.com/tracel-ai/burn
  Rust tensor / deep-learning framework, CPU/GPU/Metal/Vulkan,
  on-device personalisation and federated learning.
- **Flower** — adap/flower
  https://github.com/adap/flower
  The standard federated-learning framework (Python,
  client-server, not peer-to-peer).

**Taken in code, 30 November 2026 — `acm-ai`, Phase 2's first
workload.** Not a model, and not federated learning — the gate
in front of a local model:

- A backend trait with two operations, `generate` and `embed`,
  in `acm-ai/src/backend.rs`. Anything fancier is built on top.
- `LocalBackend`: no model, no download. Summarises the first
  sentence and embeds deterministically, so every routing and
  trust rule can be tested without a GPU.
- `OllamaBackend`: a real local model over HTTP
  (`http://localhost:11434`, `ollama pull qwen2.5:1.5b`).
  No cloud, no API key. If Ollama is not running it returns
  `AiError::Unavailable`, never a silent cloud fallback.
- `AiTask` / `run_ai_task`: the AI task is routed by the Twin
  *before* any prompt is sent. Private AI tasks only run on
  paired devices; a private task with only untrusted devices is
  an error, not a leak. The result carries a checkpoint.
- Demo step 11 shows it end to end; 8 new tests in `acm-ai`.

**Not taken:** candle-fl's training loop, Burn, any model code
of our own, any claim that distributed inference is proven here.
Mesh LLM (see `THINK_TANK.md`) is the engine to compare against
next — we are the gate, not the engine. Phase 3 benchmarks are
the place that gets decided.

## 5. Persistent sessions, durable attempts, Twin Memory — chaz and Eidetica

- **chaz** — arcuru/chaz
  https://github.com/arcuru/chaz
  [EXPERIMENTAL] Eidetica-native AI agent framework, Rust.
  An agent orchestrator (harness) built directly on its own
  decentralised database: sessions, agents, tools, scheduling,
  persistent shareable sessions, Matrix/Discord bridges. The
  author commented on this project's r/localfirst post on
  30 November 2026, and this section is the answer to that
  comment — what was learned from his project, and what was
  built from it.
- **Eidetica** — the database underneath chaz: a decentralised
  Merkle-CRDT database, synced over iroh P2P and HTTP. The
  database layer itself is the coordination: writes to a
  session DB drive agent execution (on_write callbacks), and
  the same store is what makes sessions persistent and
  shareable via tickets.

**What was learned:**
- Sessions should survive restarts. Chaz keeps conversation
  history and agent state in its database; this project kept
  its memory and conversation in memory only, and forgot
  everything on exit. That gap is now closed at file scale
  (below), not database scale.
- Record the attempt *before* running the task. Chaz records
  an attempt in the session DB first, so a completed request
  is never run again after a restart. This project had no such
  record — a restart re-ran completed work.
- Database-as-coordination: let a durable write drive what
  happens next, instead of keeping the state only in the
  running process.
- Approval gates, leak scanning and injection warnings matter
  for an agent with tools. This project's assistant has no
  tools yet, so those gates are noted here as the next step,
  not built here.
- Sync is the hard part. Chaz's author is still ironing out
  bugs in the database layer, especially around sync. This
  project's answer is deliberately smaller: a versioned merge
  with reported conflicts, plus a journal — and property tests
  proving the merge converges when updates do not conflict.

**Taken, in code, 30 November 2026 — patterns only, re-implemented from scratch:**
- Persistent memory + conversation (`acm-ai/src/persist.rs`):
  `save_assistant` / `load_assistant` write the assistant's
  memories (text, embedding, timestamp) and conversation
  history to one local JSON file, and read them back exactly.
  A corrupted or truncated file is an error, never silently
  accepted as empty.
- Durable attempt record (`acm-core/src/attempt.rs`):
  `AttemptLog` records an attempt before running, marks it
  complete after, and `has_completed` tells a restarted
  process not to re-run a finished task. File-backed, same
  corrupt-file rule.
- Twin Memory (`acm-twin/src/memory.rs`): a versioned memory
  store — key, value, version, writing device, signed by the
  Twin — merged with the TwinContext rules (higher version
  wins; same-version different-value is a reported conflict,
  never silently overwritten), journaled so a device that dies
  mid-write replays the journal on wake-up, and synced between
  two stores with private entries dropped, not leaked, when
  the peer is untrusted. Property tests prove merge
  convergence for non-conflicting updates.

**NOT taken, and why:**
- No Eidetica code, and no code from chaz at all. Both are
  AGPL-3.0, which is incompatible with this repo's Apache-2.0
  licence. Copying their code would have forced this whole
  repo onto the AGPL. The patterns were re-implemented here,
  in Rust, to fit the Twin — that is the legal line, and it
  was not crossed.
- No CRDT sync yet. Twin Memory merges in memory from a
  store the caller hands it; there is no network transport,
  no iroh, no Merkle tree. A synced Twin Memory store is the
  next step (THINK_TANK.md), not this one.
- No Matrix/Discord bridges, no ReAct tool loop, no approval
  gates, no leak scanning. The assistant has no tools to gate
  yet.
- No vector search in Twin Memory. RAG lives in `acm-ai`
  already; this store is keyed memory, not embeddings.

**What remains open:** a synced Twin Memory store across two
real devices (the Phase 1 transport, plus merge over the wire);
approval and leak gates once the assistant gains tools; and
the honest question from THINK_TANK.md — is memory that moves
with the Twin actually better than memory that lives in one
app? That is answered by using it, not by this doc.

*Update, 7 December 2026:* the synced store now exists, as a
Loro CRDT over the iroh transport — see section 6 below. It is
experimental: proven in-process, not yet over a live connection,
and the version-based merge stays the default.

## 6. Phase 1 transport, keychain, CRDT sync, second backend — iroh, keyring, Loro, mistral.rs

- **iroh** — n0-computer/iroh, Apache-2.0
  https://github.com/n0-computer/iroh
  QUIC-based P2P with an Ed25519 endpoint identity. The Twin
  ID is already the hex of an Ed25519 public key, and an iroh
  `EndpointId` *is* an Ed25519 public key — so the Twin key
  becomes the endpoint identity with no second identity to
  bind. Relays are disabled via the `Minimal` preset (the `N0`
  presets were deliberately avoided: they publish to n0's DNS
  and configure relays). `acm-net/src/transport.rs` and
  `acm-node/src/bin/node.rs` (`listen` / `send`) are the real
  node program the repo honestly lacked: two machines find
  each other and pass a task, with a 6-digit pairing code and
  a signed handshake bound to the TLS-authenticated endpoint
  id. Honest limit: the live tests are gated behind
  `ACM_NET_LIVE=1` and have never run — this sandbox blocks
  UDP, and iroh is QUIC-over-UDP. Relay-off is proven by
  configuration, not packet capture; NAT behaviour is unproven.
- **keyring** — open-source-cooperative/keyring-rs, Apache-2.0
  https://github.com/open-source-cooperative/keyring-rs
  Cross-platform OS keychain (macOS Keychain, Windows
  Credential Manager, Linux Secret Service), umbrella `v1` API.
  `acm-twin/src/keychain.rs` stores the Twin signing and
  recovery keys as separate entries, with the encrypted-file
  fallback (the existing `EncryptedTwinExport`) for headless
  Linux with no Secret Service. The biometric gate is a trait
  (`BiometricGate`) with a `NoBiometrics` stub only: the
  keyring umbrella exposes no biometric API, so the real OS
  paths (macOS `protected` + `RequireUserPresence`, Windows
  `UserConsentVerifier` / TPM) are documented in code comments
  only, unproven on hardware. No face matching, no templates,
  no embeddings — by design.
- **Loro** — loro-dev/loro, MIT
  https://github.com/loro-dev/loro
  Rust CRDT. `acm-twin/src/sync.rs` (`SyncedMemory`) syncs
  Twin Memory between paired devices over the iroh transport
  (`node sync-listen` / `sync-send`), with the signed-entry
  trust rules re-applied after import (verify signatures,
  reject other Twins, drop private entries from untrusted
  peers) and same-version conflicts reported, not silently
  resolved. The old version-based merge stays the default;
  the CRDT path is experimental. Rejected/dropped entries stay
  in the CRDT document (no GC yet); oversized updates are an
  error, never chunked.
- **mistral.rs** — EricLBuehler/mistral.rs, MIT
  https://github.com/EricLBuehler/mistral.rs
  Pure-Rust in-process LLM inference. `acm-ai/src/mistral.rs`
  is a second `AiBackend` behind the `mistral` feature flag
  (off by default, mirroring `ollama`), with the same contract:
  no model available means `AiError::Unavailable`, never a
  silent cloud fallback. No model was downloaded or run here;
  generation against a real model is unproven, and `embed`
  always returns `Unavailable` (the SDK text `Model` has no
  embedding entry point).

**Also built in this round, original to this repo:**
- Revocation (`acm-twin/src/revocation.rs`): Twin-signed
  revocation entries carried as Twin Memory entries; paired
  devices prune the device and refuse its tasks.
- Presence attestation (`acm-twin/src/attestation.rs`): a
  paired device vouches for its own owner with a signed
  attestation; only the attestation travels, never biometric
  data. Attestations are accepted only from paired, unrevoked
  devices, with expiry.
- Glue in the `node` binary: `paired.json` persistence,
  a pure `sync_peer_allowed` gate (paired + not revoked),
  and demo steps 13–16 covering keychain, revocation,
  attestation and Loro sync.

**Deliberately left out:** the attestation exchange wired into
the `node` binary (needs a real biometric gate and a live
connection); revocation entries synced via the CRDT wired to
the sync gate (the gate reads the plain store); `accept_from`
paired-only accept in the task listener; mDNS wired to iroh
addresses; any live two-machine test.

## 7. A2A handshake, MCP server, memory summarisation, GPU routing — a2aproject/A2A, modelcontextprotocol, claude-mem, OpenClaw/zeroclaw

- **A2A** — a2aproject/a2a, Apache-2.0
  https://github.com/a2aproject/a2a
  Google's agent-to-agent protocol, now under the Linux
  Foundation (26,870 stars, December 2026). Each agent
  publishes an Agent Card and agents talk JSON-RPC 2.0 tasks.
  A2A itself has no cryptographic identity — it assumes HTTP
  auth or a registry you trust. That is exactly what the Twin
  replaces: `acm-twin/src/a2a.rs` derives the card from the
  signed manifest, signs it JWS-style (EdDSA, JCS
  canonicalisation, spec §8.3), and the card's interface URL
  is bound to the Twin id. `node a2a-card` / `a2a-listen` /
  `a2a-send` carry one `SendMessage` exchange over the iroh
  channel — no HTTPS, no API key, no central server. Field
  names were checked against the real v1.0.0 spec and the
  official Java SDK; nothing was invented. Left out:
  streaming, push notifications, file/data parts,
  `ListTasks`/`CancelTask`, `securitySchemes` (auth here is
  iroh TLS + pairing, not an HTTP scheme). Honest limit: the
  exchange is proven in-process; a live two-machine exchange
  is unproven, and the `iroh://` URL is an ACM-local
  deviation.
- **MCP** — modelcontextprotocol, MIT (SDKs)
  https://github.com/modelcontextprotocol
  The Model Context Protocol is agent↔tool, not agent↔agent —
  but it is the dominant standard, and it is the bridge:
  `acm-ai/src/mcp.rs` is an MCP server (protocol 2025-06-18,
  stdio, verified against the real spec) exposing
  `twin_verify_identity`, `twin_route_task`,
  `twin_memory_read`, `twin_memory_write` and
  `twin_attest_presence`, every call passing the Twin gate
  first (signed identity proof in `params._meta.twin_identity`,
  -32002 without one). Any MCP client can use the Twin
  locally, behind its own gate. The memory store inside
  `acm-ai` is unsigned and the default attestation verifier
  refuses by design — both are seams, closed by the
  coordinator in `acm-node/src/bin/mcp_wiring.rs`: the wired
  server writes real signed entries into the Twin Memory store
  and verifies attestations for real (`node mcp-serve`, 4 tests
  plus a live stdio smoke run).
- **claude-mem pattern** — thedotmack/claude-mem, Apache-2.0
  https://github.com/thedotmack/claude-mem
  The memory wave's core trick: capture a finished session and
  compress it into persistent context (122,128 stars, December
  2026). `acm-ai/src/summarise.rs` takes the pattern and adds
  the Twin's trust: a finished assistant turn becomes a signed,
  versioned Twin Memory entry, merged through the normal rules
  — conflicts reported, unsigned entries rejected. No code
  copied; the summarisation is deterministic heuristics, not a
  model. A signature proves the Twin signed the summary, not
  that it is true.
- **OpenClaw / zeroclaw — positioning, not dependencies**
  OpenClaw (openclaw/openclaw, MIT, 395,805 stars) proves the
  personal-assistant-on-your-own-machine idea at massive scale:
  one Gateway process per host, channel adapters normalising
  WhatsApp/Telegram/Discord into one message stream, access
  policy enforced before the model sees a message. zeroclaw
  (zeroclaw-labs/zeroclaw, Apache-2.0, Rust, 33,706 stars) is
  the closest in spirit. Neither has a portable identity or a
  mesh — that gap is what the Twin fills, and the README now
  says so explicitly. Nothing copied from either; the Gateway
  and channel model are studied, not imported.
- **GPU memory / home workload sharing — original to this
  repo, in the Dormant Harvester direction:** capability
  advertisement (`acm-core/src/capability.rs`) with GPU claims
  carried inside the signed manifest, workload-kind routing
  (`route_task_for_workload`) that prefers GPU devices for
  model work and ignores the GPU for background work, and
  memory locality tags with an outbound gate
  (`acm-twin/src/memory.rs`). The Private/Public trust filter
  applies first, always. Honest limit: claims are
  self-reported; nothing probes hardware or runs a model.

**Also built in this round:** demo steps 17–20 covering the
A2A card and exchange, the MCP server, memory summarisation
and GPU routing.

## 8. What is still original

- The Cognitive Twin itself: a signed manifest carrying identity,
  profile, versioned context with conflict reporting, a signed
  paired-device list, and a recovery-key reissue path. None of the
  projects above has that as a unit.
- The routing invariant: private tasks never go to an untrusted
  device, proven by property tests over random device sets.
- The research note's open questions, especially key custody,
  recovery vs. betrayal, and revocation at household scale.

## Measured, after integration

Release build, `cargo run --release -p acm-node --bin bench`,
30 November 2026, this machine (numbers vary a few percent
between runs):

| Operation | µs/op | ops/sec |
|---|---:|---:|
| Twin sign manifest | ~64 | ~15,700 |
| Twin verify manifest | ~74 | ~13,500 |
| Signed handshake sign+verify | ~103 | ~9,700 |
| Pairing code generate | 0.49 | ~2,050,000 |
| Route task (8 devices) | 0.02 | ~42,000,000 |
| Encrypted export encrypt (Argon2id) | ~184,800 | ~5 |
| Encrypted export decrypt (Argon2id) | ~202,700 | ~5 |

Argon2id is deliberately slow — ~185 ms per export is the
*point*, it is what makes a passphrase hard to brute-force.
Everything else is microseconds, and none of it is the bottleneck
for a human-scale pairing or task.

## Tests after integration

Phase 1 round — `cargo test`: **188 passed, 0 failed**
(33 acm-ai, 36 acm-core, 13 acm-net, 29 acm-node, 77 acm-twin),
fmt and clippy clean. With the mistral feature:
`cargo test -p acm-ai --features mistral` gives 37 in acm-ai.
New tests in that round: keychain store/load/fallback (13),
iroh transport and node pairing gates (13 acm-net + 29 acm-node),
revocation pruning and router refusal (15), Loro sync
convergence and trust rules (11), mistral backend unavailability
(4), presence attestation verify/expiry/refusal (13).
The demo binary ran through 16 steps.

This round (A2A, MCP, summarisation, GPU routing) —
`cargo test`: **292 passed, 0 failed**
(86 acm-ai, 52 acm-core, 13 acm-net, 36 acm-node, 105 acm-twin),
fmt and clippy clean. With the mistral feature:
`cargo test -p acm-ai --features mistral` gives 90 in acm-ai.
New tests in this round: A2A card signing/verification and
task exchange (19 acm-twin + 3 acm-node), MCP server gate and
tools (39 acm-ai), memory summarisation (14 acm-ai), GPU
capability and workload routing (16 acm-core, 6 acm-twin
memory, 3 acm-twin manifest), MCP wiring with the real signed
store and verifier (4 acm-node).
The demo binary now runs through 20 steps.

## 9. v0.1.0 — the app: release packaging, web UI, default model, complete assistant

Four workstreams, one release. Nothing here is a dependency
taken from another project — it is the productisation of the
pieces above — except where noted.

- **Release packaging:** `[profile.release]` (opt-level 3,
  symbols stripped, no LTO), `scripts/build-release.sh` +
  `build-release.ps1`, `.github/workflows/release.yml`,
  `RELEASE.md`, `GETTING_STARTED.md`, and the `acm-setup`
  binary — Twin creation, keychain / encrypted-file storage,
  re-run safe, pairing walkthrough, `--export-node-key`
  bridge because `node` still reads `twin.key`. 11 tests.
- **Full web UI:** `node ui` — a local web app on
  `127.0.0.1:8080`, std + tokio, static assets embedded:
  Assistant chat, Twin & setup, Devices, Memory, Tasks,
  Agent Card, MCP on/off. 8 tests, all driving the real
  server over a socket.
- **Default model + complete assistant:** Qwen3-0.6B
  (Qwen/Qwen3-0.6B, ~1.5 GB, Apache-2.0) via mistral.rs,
  `scripts/download-model.sh` (user-run, checksum-verified),
  `acm-ai/src/config.rs` (explicit backend selection, no
  silent fallback), `persona.rs` (persona "Twin",
  warm/direct/honest), `tools.rs` (reminders, memory search,
  device/task routing, Twin-gated), `chat.rs`
  (`ChatSession` — the UI seam: persona + history + Twin
  Memory recall + tools in one object). No model is ever
  downloaded by the app or the build.
- **QA, wiring, docs and polish (this round):** the UI's
  `/api/chat` is wired to `ChatSession` (`do_chat` in
  `acm-node/src/http.rs`), so chat uses the persona, the
  history, the memory recall and the three tools, with the
  backend named on every reply and tool use visible as
  activity lines. Two things found while wiring:
  - The release build shipped without the `mistral` feature,
    so the release binary could never load its default model
    — a model installed, chat refused on every turn, with no
    honest reason. The build scripts and CI now build with
    `--features acm-ai/mistral`, and the docs say so.
  - `Box<dyn AiBackend>` is not `Send`, so a session owning a
    backend could not live in the node's shared state (which
    crosses threads). The session's backend is now
    `Box<dyn AiBackend + Send>`; the mistral backend is `Send`
    (verified by compiling with the feature).
  - The UI's reminder page now lists both reminder stores
    (chat-created signed Twin Memory entries and page-created
    `reminders.json` entries), with "mark done" working for
    either. The tool parser gained "at HH:MM" reminders, a
    bare "what do you remember about me?" listing, and a
    pending-reminders listing — all three were behaviours the
    UI already offered and the new parser mishandled.
  - A pre-existing flake in `acm-ai`'s config tests: two
    tests shared one temp directory by name and corrupted each
    other's files when run in parallel. Fixed with unique
    directories per test.
  - Break-and-repair: dropping the Twin Memory write-back in
    `do_chat` fails both UI end-to-end tests; restored and
    green. Demo steps 21–22 cover the wired session and the
    no-model refusal.
  - Two things found in final verification, after the release
    build: the release smoke test showed a reminder intent
    only fired when the message started with it — a lead-in
    ("Quick one: remind me to …") silently turned the turn
    into a plain model answer. The parser now finds
    "remind me to " anywhere in the message (test added).
    And `cargo test --all-features` failed the A2A
    canonical-JSON test while the plain workspace run passed:
    `canonical_json` trusted `serde_json::Map` to iterate in
    sorted order, which breaks when any crate enables the
    `preserve_order` feature. It now sorts the keys itself.
    Both fixes landed after the release binaries were built,
    so they are verified by the test suites, not by the
    release binary — re-run `scripts/build-release.sh`
    before cutting the release.

**Deliberately left out of v0.1.0:** a live two-machine run
(sandbox blocks UDP), a real model run through mistral.rs (no
model downloaded here), Windows/macOS release binaries built
and run (CI only, not yet run), phone access over the LAN
(unproven on real hardware), and a real GPU (none here).
Each is stated as unproven in `README.md`, `RELEASE.md` and
`GETTING_STARTED.md`, not implied as done.

## Tests after integration (v0.1.0)

`cargo test --workspace`: **363 passed, 0 failed**
(140 acm-ai, 52 acm-core, 13 acm-net, 53 acm-node across its
bins and integration test, 105 acm-twin),
fmt and clippy clean. With the mistral feature:
`cargo test -p acm-ai --features mistral` gives 145 in
acm-ai, and `cargo test --all-features` gives 368, green.
New tests in this round: ChatSession seam, tool intents and
accessors (8 acm-ai, plus the config temp-dir fix), UI wiring
— the no-model refusal test and the rewritten end-to-end
test covering tools, merged reminders and routing
(acm-node), demo steps 21–22.
The demo binary now runs through 22 steps.
