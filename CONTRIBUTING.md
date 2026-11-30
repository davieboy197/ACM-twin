# Contributing to ACM-twin

Thanks for looking. This is a seed, not a product — the best
contribution is a working improvement, a failing test, or a sharp
question.

## How to run it

```bash
cargo test          # 35 tests, should all pass
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo run -p acm-node --bin demo    # two-device story, end to end
cargo run --release -p acm-node --bin bench
```

CI runs all of the above on every push. If CI is red, say so in
your PR — don't pretend it isn't.

## What to work on

Good first issues are labelled on GitHub — start with the open
issues for keychain storage, revocation, and the TLS paired
connection. If you want to work on something else, open an issue
first and say what you'd change and why.

## What not to do

- Don't claim a performance or cost number you haven't measured.
  Measure it, put the machine and the command in the PR.
- Don't add FHE, ZK proofs, BFT consensus, or CRDTs yet. Those are
  explicitly deferred until Phase 3 benchmarks say distribution
  actually helps.
- Don't weaken a security invariant to make a test pass. If a
  private task can reach an untrusted device, or a tampered manifest
  verifies, that's a bug in your change, not in the test.
- Don't export a Twin in plain JSON in new code. Use
  `EncryptedTwinExport` (Argon2id + XChaCha20-Poly1305).

## How to propose a change

1. Fork the repo, make a branch.
2. Add or update a test that proves your change — property tests
   in `proptest` are preferred for routing and merge invariants.
3. Run `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
   and `cargo test` before you push.
4. Open a PR with: what changed, why, what you measured, and
   what you deliberately did *not* do.

## Questions

Open a GitHub Discussion, not an issue, for questions. Issues are
for work. The open questions in `RESEARCH.md` — key custody,
recovery vs. betrayal, revocation at household scale — are good
places to start a discussion.
