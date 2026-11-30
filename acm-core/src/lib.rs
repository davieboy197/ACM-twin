//! Core types for the ACM prototype.
//! Scope: device identity, capability advertisement, and simple task routing.
//! Not included: encryption of task payloads, consensus, FHE, ZK proofs.

pub mod device;
pub mod identity;
pub mod pairing;
pub mod self_resolve;
pub mod task;

pub use device::{Capability, DeviceId, TrustLevel};
pub use identity::{DeviceIdentity, IdentityError, SignedCapability};
pub use pairing::{fresh_nonce, PairingCode, PairingError, SignedHandshake};
pub use self_resolve::{
    resolve_task_failure, FailureKind, Resolution, SelfResolveError, MAX_ATTEMPTS,
};
pub use task::{route_task, KnownDevice, Sensitivity, Task, TaskError};
