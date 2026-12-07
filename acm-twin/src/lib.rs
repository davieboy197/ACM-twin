//! Cognitive Twin for the ACM prototype.
//!
//! The Twin is a personal AI identity: a long-term signing key, a profile,
//! versioned context, and a signed list of paired devices. The signed
//! manifest is what travels between devices.
//!
//! Hard limits, stated in `COGNITIVE_TWIN.md` and repeated here:
//! - Exported Twin files contain private keys in plain JSON. Do not share
//!   them. Real storage is `keychain`: the OS keychain where one exists,
//!   else the encrypted-file fallback (`EncryptedTwinExport`).
//! - Biometric unlock is a gate, not a matcher: `keychain::BiometricGate`
//!   lets the OS check the owner and release the key. The only
//!   implementation here is `NoBiometrics` (a stub) — no face or voice
//!   matching code exists anywhere in this repo, by design.
//! - No FHE, no ZK proofs, no consensus.
//! - A signature proves possession of a key, not trust. Trust comes from
//!   pairing, which is Phase 1 work.

pub mod attestation;
pub mod context;
pub mod export;
pub mod identity;
pub mod keychain;
pub mod manifest;
pub mod memory;
pub mod revocation;
pub mod sync;

pub use context::{ContextEntry, TwinContext};
pub use export::{EncryptedTwinExport, ExportError};
pub use identity::{TwinError, TwinId, TwinIdentity};
pub use manifest::{PairedDevice, TwinExport, TwinManifest, TwinProfile};
pub use memory::{JournalRecord, MemoryError, MergeReport, SignedMemoryEntry, TwinMemoryStore};
