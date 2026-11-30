//! Cognitive Twin for the ACM prototype.
//!
//! The Twin is a personal AI identity: a long-term signing key, a profile,
//! versioned context, and a signed list of paired devices. The signed
//! manifest is what travels between devices.
//!
//! Hard limits, stated in `COGNITIVE_TWIN.md` and repeated here:
//! - Exported Twin files contain private keys in plain JSON. Do not share
//!   them. Real storage must use the OS keychain / secure enclave.
//! - No biometric unlock, no FHE, no ZK proofs, no consensus.
//! - A signature proves possession of a key, not trust. Trust comes from
//!   pairing, which is Phase 1 work.

pub mod context;
pub mod export;
pub mod identity;
pub mod manifest;
pub mod memory;

pub use context::{ContextEntry, TwinContext};
pub use export::{EncryptedTwinExport, ExportError};
pub use identity::{TwinError, TwinId, TwinIdentity};
pub use manifest::{PairedDevice, TwinExport, TwinManifest, TwinProfile};
pub use memory::{JournalRecord, MemoryError, MergeReport, SignedMemoryEntry, TwinMemoryStore};
