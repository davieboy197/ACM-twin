# Example: verify a manifest, tamper with it, watch it fail

## The question

An agent is handed a Twin manifest file. Is it real — signed by
the Twin it claims to be — or has someone changed it?

## With the CLI

```sh
twin verify manifest.json
# manifest: valid
# recovery: valid
```

Change one value in the file (for example the tone preference
from `warm` to `cold`) and run it again:

```sh
twin verify manifest-tampered.json
# manifest: INVALID
# recovery: INVALID
# (exit code 1)
```

One changed byte breaks the signature. There is no "mostly
valid".

## With the Rust API

```rust
use acm_twin::{TwinContext, TwinIdentity, TwinProfile};

let twin = TwinIdentity::generate();
let mut context = TwinContext::new();
context.set("pref.tone", "warm");
let manifest = twin
    .sign_manifest(TwinProfile::new("Alex"), context, vec![])
    .unwrap();

// The real thing verifies, main signature and recovery both.
assert!(manifest.verify().is_ok());
assert!(manifest.verify_recovery().is_ok());

// Tamper with it: one context value changes.
let mut tampered = manifest.clone();
tampered.context.set("pref.tone", "cold");
assert!(tampered.verify().is_err());

// A device is trusted only if it is in the signed list.
use acm_core::DeviceId;
use acm_twin::PairedDevice;
use acm_core::TrustLevel;
let manifest = twin
    .sign_manifest(
        TwinProfile::new("Alex"),
        TwinContext::new(),
        vec![PairedDevice::new(
            DeviceId("laptop".into()),
            TrustLevel::Paired,
            "laptop",
        )],
    )
    .unwrap();
assert!(manifest.is_paired(&DeviceId("laptop".into())));
assert!(!manifest.is_paired(&DeviceId("stranger".into())));
```

## What to do with the answer

- Valid → the agent may trust the manifest's paired-device
  list and context as far as the signature reaches. A
  signature proves possession of a key, not trust — trust
  still comes from pairing.
- Invalid → reject the manifest entirely. Do not use its
  context, do not use its device list, do not "fix" it.
- Recovery-only manifest (main key lost, reissued by the
  recovery key) → `verify()` fails by design; use
  `verify_recovery()` for that case.
