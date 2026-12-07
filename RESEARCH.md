# ACM Twin — research note

A prototype, not a paper claim. Everything below is checkable in this
repository: run the commands, read the tests, break the code and watch
it fail (see the break/repair exercise in the project history).

## The claim, narrowed

Not "the full ACM works". The claim is narrower, and testable:

> A personal AI identity — a Cognitive Twin — can be represented as a
> signed manifest, carried between devices you own, with private work
> provably never routed to an untrusted device, and with context that
> merges without silent loss.

That is what `acm-twin` + `acm-core` implement. Everything else in
the ACM spec (FHE, ZK, BFT, 6G) is explicitly out of scope
until this loop is proven. (CRDT sync used to be in that list —
a Loro CRDT now syncs Twin Memory, experimentally; see
invariants 41–43.)

## Invariants, and how they are proven

These are not assertions in a spec. They are tests in the code.

### Routing

1. **Private tasks never go to an untrusted device**, however strong
   that device is. Hand test + property test over random device sets
   (`acm-core/src/task.rs`, `property_tests`).
2. **Public tasks pick the highest routing score** among eligible
   devices. Property test over random device sets.
3. **Routing score is finite and non-negative** for random hardware
   profiles. Property test.

### Twin identity and manifest

4. **Twin ID = hex of the public key.** No registry, recomputable
   by anyone holding the key.
5. **A tampered manifest fails verification.** One changed context
   byte breaks the Ed25519 signature.
6. **A recovery-only manifest fails main verification** but passes
   recovery verification — the two paths are deliberately distinct.
7. **Export / import round-trips** preserve the Twin ID and a
   verifiable manifest.

### Context merge

8. **Merge is idempotent**: merging the same context twice changes
   nothing the second time. Property test.
9. **Merging with an empty context changes nothing.** Property test.
10. **Setting a value always increases its version by exactly 1.**
    Property test.
11. **Same-version, different-value merges are conflicts**, reported
    to the caller, with the local value kept. Never silently overwritten.

### Self-resolution

12. **A private task stranded by a dead device resumes on a paired
    device, never on an untrusted one**, however strong that device
    is. Hand tests + property test (`acm-core/src/self_resolve.rs`).
13. **The failed device is never chosen again** for that task, even
    if it is the strongest eligible device.
14. **A private task with no paired device left is held and
    escalated, not leaked** to an untrusted device.
15. **Self-resolution stops after 3 attempts** and gives up, instead
    of retrying forever.
16. **A woken device continues a held task from its checkpoint,
    not from the start** — 6 of 10 steps done means step 7.
17. **A woken device never steals a task already resumed
    elsewhere**, and never duplicates a task that already finished.
18. **A woken untrusted device cannot continue a private task.**

### AI integration

19. **A private AI task is routed before any prompt is sent** —
    routing succeeds first, then the backend is called. A prompt
    is never handed to a backend before the Twin has chosen a
    device for it.
20. **A private AI task never runs on an untrusted device**, even
    if that device has the bigger model. A public AI task may use
    the fastest device, trusted or not.
21. **An AI task with only untrusted devices available is an
    error, not a leak** — the task is held, exactly like a private
    compute task with no eligible device.
22. **The Ollama backend fails cleanly when Ollama is not
    running** — `AiError::Unavailable`, not a hang and not a
    silent fallback to a cloud model. There is no cloud fallback
    in this crate at all.

### The full local assistant

23. **A relevant memory ranks first in retrieval**, and an
    irrelevant memory scores lower. Hand tests + a property test
    that cosine similarity is always in [-1, 1] and is 1.0 for a
    vector against itself (`acm-ai/src/memory.rs`).
24. **The RAG prompt always contains the retrieved memories
    verbatim** — if it did not, the answer would be ungrounded
    and the retrieval pointless. Hand test.
25. **An assistant turn stores the exchange in history and in
    memory**, so a follow-up can retrieve what the assistant
    was told. Hand test: told "my favourite colour is blue",
    asked later, the answer contains "blue" and names the
    memory it used.
26. **A private assistant turn with only untrusted devices is
    an error, not a leak** — routing runs before any prompt
    reaches a backend, and no answer or memory is stored from
    a turn that never ran.
27. **Conversation history renders in order, with roles**,
    and summarising an empty conversation is not an error.

### Persistence (learned from chaz)

28. **Save/load round-trips preserve memories and order.**
    Saving an assistant and loading it back keeps every
    memory's text, embedding and timestamp, and every
    conversation message in order with its role — and the
    loaded memory still retrieves. Hand tests in
    `acm-ai/src/persist.rs`.
29. **A corrupted or truncated file is an error, never an
    empty store.** Truncated JSON, an empty file, an unknown
    message role, and an unsupported version all fail the
    load. Accepting a damaged file as empty would silently
    lose the user's memories.
30. **A completed attempt is not re-run after a restart.**
    `AttemptLog` records the attempt before running and marks
    it complete after; after a save, drop and reload, a
    completed task is refused a second run, while an
    incomplete attempt can be retried. Hand tests in
    `acm-core/src/attempt.rs`.

### Twin Memory

31. **Merge takes the higher version, and reports same-version
    conflicts instead of silently overwriting.** The local
    value is kept and the key is reported. Hand tests in
    `acm-twin/src/memory.rs`, plus a property test that merge
    never silently overwrites.
32. **Merge converges for non-conflicting updates, in either
    order.** Two stores built from disjoint keys, merged in
    either direction, end up with exactly the same entries,
    and nothing is lost. Property test — the sync property
    chaz had to iron out the hard way.
33. **Private memory never syncs to an untrusted peer.**
    Merging a store from an untrusted peer drops its private
    entries — they are not read, not stored, not leaked —
    while public entries are taken. The same entries from a
    paired peer are taken. Hand test.
34. **Journal replay after a kill restores committed writes
    and skips uncommitted ones.** Replaying a journal after a
    simulated kill restores every committed entry at the right
    version; a record marked uncommitted never appears. A
    tampered entry fails signature verification, and an entry
    from a different Twin is rejected on merge.

### Keychain storage

35. **The Twin key goes to the OS keychain, or to an encrypted
    file — never to a plain file.** `TwinKeychain::store` /
    `load` write the signing and recovery keys as separate
    keychain entries; where the keychain is unavailable the
    file fallback reuses the existing `EncryptedTwinExport`
    (Argon2id + XChaCha20-Poly1305). A `NotFound` (never stored)
    is distinct from `Unavailable` (keychain down) — the caller
    can tell "no key yet" from "the store is broken". Hand
    tests in `acm-twin/src/keychain.rs`.
36. **The biometric gate is a yes/no, never a matcher.** The
    gate's contract is: the OS checks the owner and releases
    the key, or refuses. The only implementation in this repo
    is `NoBiometrics`, a stub that refuses. There is no face
    matching, no voiceprint, no template, no embedding anywhere
    in the code — by design, not by omission.

### Revocation

37. **A revoked device is pruned from the paired list and
    refused work.** A Twin-signed revocation entry, carried as
    a Twin Memory entry, makes `apply_revocations` drop the
    device and `refuse_task_from` refuse its tasks. Hand tests
    in `acm-twin/src/revocation.rs`.
38. **Replaying an old manifest does not un-revoke.** The
    earliest `revoked_from` per subject wins and is never
    dropped, so an old paired list re-imported after a
    revocation is pruned again on the next apply.

### Presence attestation

39. **An attestation is a signed statement, not biometric
    data.** It says "this paired device verified its Twin
    owner locally at this time", signed by the attesting Twin,
    with a 10-minute validity and a 120-second freshness window
    on the local check. Only the attestation travels; face and
    voice data never leave the capturing device. Hand tests in
    `acm-twin/src/attestation.rs`, including expired and
    wrong-Twin attestations refused.
40. **Attestations are accepted only from paired, unrevoked
    devices.** An attestation from an unpaired device, or from
    a device whose key has been revoked, is refused — the
    trust comes from the paired-device list, not from the
    attestation itself.

### Twin Memory sync (Loro CRDT)

41. **Sync converges across devices, with conflicts reported
    not silently resolved.** Two `SyncedMemory` stores exchange
    updates and end up with the same entries; a same-version
    different-value conflict survives the exchange as a
    reported conflict with the local value kept, never as a
    silent last-write-wins. Hand tests in `acm-twin/src/sync.rs`.
42. **The signed-entry trust rules survive the CRDT.** After
    import, signatures are verified, entries from another Twin
    are rejected, and private entries from untrusted peers are
    dropped — the CRDT carries bytes, the Twin decides trust.
43. **Sync is paired-only.** The `node sync-send` / `sync-listen`
    path refuses unpaired and revoked peers before any bytes
    move, verified by a live run of the refusal (the gate runs
    before the transport opens). The CRDT path is experimental:
    proven in-process, not yet over a live connection, and the
    plain version-based merge stays the default.

### Transport

44. **The Twin key is the endpoint identity, and relays are
    off.** An iroh `EndpointId` is an Ed25519 public key, so
    the Twin ID is the endpoint id — no separate identity to
    bind. The `Minimal` preset configures no relays, so a
    connection is direct only. Pairing is a 6-digit code plus a
    signed handshake bound to the TLS-authenticated endpoint
    id. Hand tests in `acm-net/src/transport.rs` and
    `acm-node/src/bin/node.rs`. Honest limit: the live tests are
    gated behind `ACM_NET_LIVE=1` and have never run — this
    sandbox blocks UDP, and iroh is QUIC-over-UDP. Relay-off is
    proven by configuration, not by packet capture.

### Mistral backend

45. **The mistral.rs backend fails cleanly with no model.**
    Like Ollama, a missing or unloadable model returns
    `AiError::Unavailable` — never a panic, never a silent
    cloud fallback. Hand tests in `acm-ai/src/mistral.rs`.
    No model has been downloaded or run here; generation
    against a real model is unproven.

All seven are hand tests in `acm-ai/src/task.rs`,
`acm-ai/src/ollama.rs`, `acm-ai/src/conversation.rs`,
`acm-ai/src/memory.rs` and `acm-ai/src/assistant.rs`. The local
backend is deterministic, so the routing and retrieval tests do
not depend on a model being installed.

### A2A handshake

46. **A signed Agent Card proves the Twin, not just a key.** The
    card is derived from the signed manifest and signed
    JWS-style (EdDSA, JCS canonicalisation, spec §8.3). Verification
    binds the card's interface URL to the `kid` Twin id: a card
    re-pointed at another Twin fails at the endpoint check even
    though its signature is valid. One `SendMessage` in returns
    one completed Task. Hand tests in `acm-twin/src/a2a.rs`
    (A2A v1.0.0, verified against the real a2aproject/A2A spec).
    Honest limit: the task exchange is proven in-process; a
    live two-machine exchange is unproven — this sandbox blocks
    UDP, and the `iroh://` interface URL is an ACM-local
    deviation a stock HTTPS A2A client cannot dial.

### MCP server

47. **Every MCP tool call passes the Twin gate first.** A call
    with no signed identity proof in `params._meta.twin_identity`
    is refused with -32002 before any tool runs; a Private task
    or private memory write from an untrusted caller is refused
    at the gate. Hand tests in `acm-ai/src/mcp.rs` (MCP protocol
    2025-06-18, stdio, verified against the real spec).
    The unsigned store and refusing verifier inside `acm-ai`
    are seams, not the finished shape: `acm-node` closes them
    (`mcp_wiring.rs`, `node mcp-serve`) with the real signed
    Twin Memory store and the real attestation verifier, proven
    by 4 tests and a live stdio smoke run.

### Memory summarisation

48. **A finished turn becomes a signed memory entry.** The
    summary and key facts are versioned and signed by the Twin
    and merged through the normal trust rules — a conflicting
    summary is reported, never silently overwritten; an unsigned
    or tampered entry is rejected. Hand tests in
    `acm-ai/src/summarise.rs` and `acm-ai/src/assistant.rs`.
    Honest limit: fact extraction is cue-word heuristics, not
    a model. A signature proves the Twin signed the summary,
    not that it is true.

### GPU capability and home workload routing

49. **Model work prefers a GPU device; Private work never
    leaves the home mesh to reach one.** GPU claims ride inside
    the signed manifest, so a tampered manifest yields no
    claims at all. Routing by workload kind prefers GPU-bearing
    devices for model work and ignores the GPU for background
    work; the Private/Public trust filter applies first, so an
    untrusted device with the bigger GPU is never chosen for a
    Private task. Hand tests in `acm-core/src/capability.rs`,
    `acm-core/src/task.rs` and `acm-twin/src/manifest.rs`.
50. **Private memory never leaves for an untrusted peer, and
    OnDevice entries never leave at all.** The outbound gate
    (`can_leave_device` / `outbound_entries`) is the code path
    a sync transport must use — reading the entry map directly
    bypasses it. Hand tests in `acm-twin/src/memory.rs`.
    Honest limit: GPU claims are self-reported. The signature
    proves who claimed a GPU, not that the GPU exists. Nothing
    here probes hardware, runs a model, or moves work across a
    network.

### The complete assistant, wired to the app (v0.1.0)

51. **Chat without a model is refused with the fix, never
    answered as if a model were there.** `ChatSession::chat`
    returns `ChatError::NoModel` carrying the full user-facing
    message (what is missing, the one command that installs it);
    the UI returns it as the answer with `"ok": false` and
    records nothing in the conversation history. Hand tests in
    `acm-ai/src/chat.rs`, plus the UI test
    `chat_without_model_refuses_with_the_fix` driving the real
    server over a socket.
52. **The three tools run with no model.** Reminders, memory
    search and device routing need no backend — the same UI
    test proves a reminder is created while chat is refused.
53. **Backend selection is explicit and never silently swaps.**
    `AiConfig::resolve` decides once (config file, then
    environment); `build_backend` returns `None` for `NoModel`,
    never another backend; an Ollama backend that is not
    running fails the turn with `AiError::Unavailable`, it does
    not fall back to the local backend. The UI names the
    resolved backend on every reply and on the status page.
54. **The UI session owns the conversation; Twin Memory is
    handed fresh each turn and written back.** `do_chat` clones
    the shared store into the session before the turn and takes
    the session's copy back afterwards, so Memory-page writes
    are visible to chat and turn summaries land in the shared
    store. Proven by break-and-repair: dropping the write-back
    fails both UI end-to-end tests (turn summaries vanish from
    `/api/memory`).
55. **Chat reminders are signed Twin Memory entries, listed
    with page-created ones.** The Reminders page merges both
    stores (distinct id namespaces, sorted by due time) and
    "mark done" works for either through the same endpoint.
    Hand tests in the UI end-to-end test.
56. **Bare questions list, they do not search for a word.**
    "What do you remember about me?" lists Twin Memory instead
    of searching for "me" and finding nothing; "What reminders
    do I have?" lists pending reminders, not just the due ones.
    Hand tests in `acm-ai/src/chat.rs`.
57. **A reminder intent fires wherever it appears in the
    message.** "Quick one: remind me to file the report in 5
    minutes" creates the reminder, not just a message that
    starts "Remind me to …". Found during the release smoke
    test: a lead-in before the intent silently turned the turn
    into a model answer with no reminder. Hand test
    `intent_parser_reminder_with_lead_in` in
    `acm-ai/src/chat.rs`. The bare-memory list (56) stays
    exact-match on purpose — "do you remember the oven?" is a
    search for "the oven", not a list.
58. **Canonical JSON sorts keys itself; it never trusts the
    map's iteration order.** `canonical_json` (RFC 8785) used
    to rely on `serde_json::Map` iterating in sorted order,
    which is only true without the `preserve_order` feature —
    with `--all-features` another crate enables it, the map
    keeps insertion order, and the A2A canonicalization test
    fails. `write_canonical` now sorts the keys explicitly
    (byte order, which equals UTF-16 code-unit order for the
    ASCII keys we emit). Caught by `cargo test
    --all-features`; the plain workspace run passed and hid it.

### 6G — a future direction, not a build

Direct device-to-device radio links, when they arrive, would
strengthen this mesh: discovery and transport would no longer
depend on the home Wi-Fi or LAN being up, and two devices in
the same room could talk with less latency and fewer hops.
That is a direction, not a design and not a timeline — no 6G
code exists in this repo, and no date is claimed for it.

Property tests use `proptest`. If an invariant fails, proptest shrinks
the input to the smallest failing case — that is the point: a
researcher can trust the invariant more than a hand-picked example.

## Measured performance

Measured 30 November 2026, on this machine, release build,
`cargo run --release -p acm-node --bin bench`:

| Operation | µs/op | ops/sec |
|---|---:|---:|
| Device sign capability | 37.86 | 26,411 |
| Device verify capability | 74.27 | 13,465 |
| Twin sign manifest | 78.76 | 12,697 |
| Twin verify manifest | 79.32 | 12,607 |
| Twin verify recovery | 82.60 | 12,106 |
| Route task (8 devices) | 0.03 | 30,975,912 |

Interpretation, honestly: signing and verification are Ed25519 over a
small JSON payload — tens of microseconds, thousands per second, far
faster than any human-scale pairing or task routing needs. Routing is
a linear scan, O(n) in devices, negligible at household scale.
These numbers say nothing about FHE, ZK, model inference, or network
latency, which are the expensive parts of the full vision and are not
measured here.

## Threat model

Assumed attacker: on the local network, can impersonate a device,
tamper with a manifest, or replay an old one. Can steal a device.

Not assumed: hardware/OS trustworthy, biometrics are identity,
a signature proves trust.

Known gaps, stated in `COGNITIVE_TWIN.md`:

- Exported Twin files contain private keys in plain JSON.
  The keychain module is the storage to use; the `node`
  key file (`twin.key`) is a prototype store that still
  holds keys in the clear.
- No OS keychain / secure-enclave storage yet — closed for the
  keychain path (`acm-twin/src/keychain.rs`, keyring 4.x),
  but the platform-store path is unproven on this machine
  (no Secret Service here) and the biometric gate is a stub
  (`NoBiometrics`) — no real OS-gated unlock has been proven.
- No revocation service. Revocation is signing a new manifest
  without the lost device. — now partly closed: Twin-signed
  revocation entries propagate as Twin Memory entries
  (`acm-twin/src/revocation.rs`), but syncing them across
  devices over the CRDT is not yet wired to the sync gate,
  which reads the plain store.
- No protection against a device that already holds the key and
  is compromised.
- Recovery key is powerful by design: it can reissue the Twin.
  If it leaks, it betrays the Twin.

## How to reproduce

```bash
cargo test          # 363 tests: unit + property tests
cargo test -p acm-ai --features mistral   # 5 more (145 in acm-ai)
cargo fmt --check
cargo clippy --all-targets
cargo run -p acm-node --bin demo    # two-device scenario, end to end (22 steps)
cargo run --release -p acm-node --bin bench
```

CI (`.github/workflows/ci.yml`) runs fmt, clippy with `-D warnings`,
tests, and the demo on every push / pull request.

## Open questions for researchers

1. **Key custody:** where should the Twin private key live on a
   phone, a laptop, and a Pi, and how is it unlocked without
   becoming the weakest link? *Partial answer, 7 December 2026:*
   in the OS keychain via keyring, gated by the OS biometric
   prompt, with an encrypted-file fallback for headless
   machines — but the platform-store path and the real
   biometric gate are still unproven on hardware.
2. **Recovery vs. betrayal:** is there a recovery design that is
   both usable after losing a device and safe if the recovery key
   leaks? What trade-off would you choose, and why?
3. **Revocation at household scale:** how do you tell every device
   you own that a key has rotated, when some of them are offline?
   *Partial answer, 7 December 2026:* Twin-signed revocation
   entries carried as Twin Memory entries, honoured by paired
   devices — but the entries still need the live sync path to
   reach an offline device when it wakes.
4. **Context merge beyond highest-version-wins:** what should
   happen when two devices edit the same entry at the same version
   for weeks? Is a human conflict report enough?
5. **When does distribution actually help?** Phase 3 benchmarks
   (local vs. remote, latency, energy, battery) are the next
   experiment. If they show local wins, that is a result, not a failure.
6. **What would you steal?** If you were reviewing this as an
   attacker, which piece — the manifest, the routing, the export,
   the recovery — would you attack first, and what would you change?
7. **Self-resolution, honestly:** is a task that dies mid-flight
   really an unseen problem, or just an unhandled one? TentaFlow
   falls back to a bigger device at routing time and OpenDrop
   re-pairs a device that is found again — does this module's
   resume + hold + give-up loop close a gap they leave, or is it
   the same idea in different words? Argue with the claim, not
   the code.

## What to steal, what to argue with

Steal: the Twin manifest shape, the routing invariant, the
context-merge conflict rule, the property tests.

Argue with: the routing score (a made-up formula, not a benchmark),
the recovery design, the unproven live transport (no real
two-machine iroh test has run), and every
performance or cost number in the original ACM spec — none of those
are in this prototype, on purpose.
