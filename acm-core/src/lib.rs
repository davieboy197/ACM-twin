//! Core types for the ACM prototype.
//! Scope: device identity, capability advertisement, and simple task routing.
//! Not included: encryption of task payloads, consensus, FHE, ZK proofs.

pub mod attempt;
pub mod capability;
pub mod device;
pub mod identity;
pub mod pairing;
pub mod self_resolve;
pub mod task;

pub use attempt::{AttemptError, AttemptLog, AttemptRecord, AttemptStatus};
pub use capability::{collect_verified, AdvertisedCapability, GpuInfo, WorkloadKind};
pub use device::{Capability, DeviceId, TrustLevel};
pub use identity::{DeviceIdentity, IdentityError, SignedCapability};
pub use pairing::{fresh_nonce, PairingCode, PairingError, SignedHandshake};
pub use self_resolve::{
    on_wake_up, resolve_task_failure, FailureKind, Resolution, SelfResolveError, TaskCheckpoint,
    WakeUpDecision, MAX_ATTEMPTS,
};
pub use task::{route_task, route_task_for_workload, KnownDevice, Sensitivity, Task, TaskError};
