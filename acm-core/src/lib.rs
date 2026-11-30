//! Core types for the ACM prototype.
//! Scope: device identity, capability advertisement, and simple task routing.
//! Not included: encryption of task payloads, consensus, FHE, ZK proofs.

pub mod device;
pub mod identity;
pub mod task;

pub use device::{Capability, DeviceId, TrustLevel};
pub use identity::{DeviceIdentity, IdentityError, SignedCapability};
pub use task::{route_task, KnownDevice, Sensitivity, Task, TaskError};
