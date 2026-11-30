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
the ACM spec (FHE, ZK, BFT, CRDTs, 6G) is explicitly out of scope
until this loop is proven.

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

All seven are hand tests in `acm-ai/src/task.rs`,
`acm-ai/src/ollama.rs`, `acm-ai/src/conversation.rs`,
`acm-ai/src/memory.rs` and `acm-ai/src/assistant.rs`. The local
backend is deterministic, so the routing and retrieval tests do
not depend on a model being installed.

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
- No OS keychain / secure-enclave storage yet.
- No revocation service. Revocation is signing a new manifest
  without the lost device.
- No protection against a device that already holds the key and
  is compromised.
- Recovery key is powerful by design: it can reissue the Twin.
  If it leaks, it betrays the Twin.

## How to reproduce

```bash
cargo test          # 23 tests: unit + property tests
cargo fmt --check
cargo clippy --all-targets
cargo run -p acm-node --bin demo    # two-device scenario, end to end
cargo run --release -p acm-node --bin bench
```

CI (`.github/workflows/ci.yml`) runs fmt, clippy with `-D warnings`,
tests, and the demo on every push / pull request.

## Open questions for researchers

1. **Key custody:** where should the Twin private key live on a
   phone, a laptop, and a Pi, and how is it unlocked without
   becoming the weakest link?
2. **Recovery vs. betrayal:** is there a recovery design that is
   both usable after losing a device and safe if the recovery key
   leaks? What trade-off would you choose, and why?
3. **Revocation at household scale:** how do you tell every device
   you own that a key has rotated, when some of them are offline?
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
the recovery design, the lack of keychain storage, and every
performance or cost number in the original ACM spec — none of those
are in this prototype, on purpose.
