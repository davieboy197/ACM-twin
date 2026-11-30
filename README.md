# ACM — Phase 0 prototype

A narrow, working slice of the Ambient Cognitive Mesh. Not the full ACM spec.

## What it does

- Device identity with Ed25519 keys
- Signed capability advertisements, with tamper detection
- A routing function that refuses to send private tasks to untrusted devices
- **Cognitive Twin (`acm-twin`, see `COGNITIVE_TWIN.md`):** Twin identity
  (Ed25519, ID = hex of public key), profile, versioned context with
  conflict reporting on merge, signed paired-device list, signed
  manifest, JSON export/import for migration, and recovery-key
  reissue of a new Twin after the main key is lost
- A passing test suite (`cargo test`)

## What it does NOT do

- No networking — no mDNS, no TLS, no two-device exchange. That's Phase 1.
- No pairing. Nothing marks a device as `Paired` yet, so private tasks have nowhere to go outside tests.
- No actual task execution. That's Phase 2.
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
everything checkable in this repo. See `INTEGRATION.md` for what
was borrowed from other projects (OpenDrop / TentaFlow pairing,
exo mDNS discovery, colorful encrypted export, candle-fl / Burn /
Flower for Phase 2) and what is still original. CI runs fmt, clippy, tests,
and the demo on every push.
