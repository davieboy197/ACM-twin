# The Cognitive Twin — what it is, and what it is not

## What it is

The Cognitive Twin is your personal AI identity. It is not a device, not a
model, and not an account with a company.

It is the thing that moves with you:

- **Identity:** a long-term Ed25519 keypair. The public key *is* the Twin ID.
  Anything claiming to be your Twin must prove it holds the private key.
- **Profile:** a name, a creation time, and a version number. Small, signed,
  and portable.
- **Context:** the durable memory your Twin carries — preferences, facts,
  projects, and the devices it trusts. Each context entry is versioned, so a
  newer device can tell whether it is behind, ahead, or in conflict.
- **Devices:** the list of your paired devices, each with its own DeviceId
  and trust level. A device is trusted only because your Twin said so, by
  signing that list.
- **Manifest:** a signed snapshot of all of the above. The manifest is what
  actually travels between devices. If one byte changes, the signature fails.

In short: the Twin is the *who*, the devices are the *where*, and the model
is the *how*. The mesh routes work to devices. The Twin decides who is
allowed to ask, and what is allowed to leave your control.

## Why it is the key

Without a Twin, a mesh is just a cluster: devices sharing compute with no
idea who they belong to, what they are allowed to do, or what they must
never share.

With a Twin:

1. A private task can only go to a device your Twin has paired.
2. A capability advertisement can be checked: "did *my* Twin sign this?"
3. Context follows you, instead of living in one company's cloud.
4. You can revoke a device by signing a new manifest without it.

## Threat model — stated honestly

This prototype assumes:

- An attacker may be on your local network and may try to impersonate a
  device, tamper with a manifest, or replay an old one.
- An attacker may steal a device. If they also get the Twin private key
  from it, they *can* impersonate your Twin until you revoke and re-key.
  There is no magic that prevents that in software alone.

It does **not** assume:

- Hardware and operating systems are trustworthy. They are not, in the
  full vision. This prototype cannot prove that on its own.
- Biometrics are a secure identity. They are not, here. Biometrics are
  used, in the real world, to *unlock* a key that lives in a secure
  enclave. They are not the key itself, and they cannot be revoked if
  leaked. This prototype does not implement biometric unlock at all.
- A signature proves trust. It only proves *possession of a key*.
  Trust comes from pairing — you explicitly approving a device — which
  is Phase 1 work, not done here.

## What this code does

`acm-twin` implements, in compiling Rust with tests:

- Twin identity generation (Ed25519, OS randomness)
- Twin ID derived from the public key (hex)
- Signing and verifying a Twin manifest
- Context entries with versions, and merging two contexts by
  highest-version-wins (with a conflict list, not silent overwrite)
- Paired-device list, signed as part of the manifest
- Export / import of a Twin as JSON, for migration to a new device
- Recovery: a separate recovery keypair, whose public key is embedded
  in the manifest. The recovery private key can re-sign a new manifest
  if the main key is lost. **This is the most dangerous part of the
  design, and it is deliberately kept explicit.**

## What this code does NOT do

- No encryption of the exported Twin. The export contains a private
  key in plain JSON. Anyone who gets that file *is* your Twin.
  Do not share it, email it, or store it unencrypted. Real key
  storage is the OS keychain (`acm-twin/src/keychain.rs`, keyring);
  the platform-store path is unproven on this machine and the
  `node` key file (`twin.key`) still holds keys in the clear.
- Biometric unlock exists only as a gate, not a matcher: the OS
  checks the owner and releases the key, or refuses. The only
  implementation here is a `NoBiometrics` stub — no real OS-gated
  unlock has been proven, and no face or voice matching code
  exists in this repo, by design. No hardware enclave binding.
- No revocation server, no distributed revocation. Revocation here
  is: sign a revocation entry and carry it as a Twin Memory entry
  (`acm-twin/src/revocation.rs`), and paired devices prune the
  device and refuse its tasks. Syncing revocations to an offline
  device still depends on the live sync path reaching it.
- No FHE, ZK proofs, or consensus. The manifest is a signed
  document, not a proof about its contents.
- No protection against a compromised device that already holds the
  key. If the device is compromised, the Twin on it is compromised.
- No automatic conflict resolution for context beyond
  highest-version-wins. If two devices edit the same entry at the
  same version, that is reported as a conflict for a human to resolve.

## The hard parts, in order

1. **Key custody.** Where the private key lives, how it is unlocked,
   and what happens when a device is lost or stolen. This is where
   most real projects fail.
2. **Recovery.** A recovery key that can rescue you is also a key
   that can betray you if it leaks. There is no recovery design that
   is both easy and safe; every choice is a trade-off, and it must
   be chosen explicitly.
3. **Revocation and re-keying.** Rotating a Twin key without losing
   your context, your pairings, and your history — and making sure
   old devices stop being trusted.
4. **Context sync.** Merging memory from two devices that have both
   changed while offline, without silently losing either side.
5. **Biometrics, done properly.** Unlock-only, on-device, revocable
   by re-keying — never as the identity itself.

If those five are not solved, the rest of the mesh is plumbing.
If they are solved, even imperfectly and explicitly, the Twin
becomes usable.
