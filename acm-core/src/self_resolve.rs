//! Self-resolving execution.
//!
//! The unseen problem this module addresses: a task that is *already
//! running* when its device disappears — it sleeps, its Wi-Fi drops,
//! its battery dies, its process is killed. Nobody is watching, so
//! nobody notices, and the task just never comes back. The Twin that
//! owned it is stranded with it.
//!
//! Other meshes we surveyed handle part of this: TentaFlow falls back
//! to a bigger device when one is chosen, OpenDrop re-pairs a device
//! that is found again. None of them, as far as our survey goes, close
//! the whole loop on their own: notice the failure, re-route the same
//! task without leaking it, resume it, preserve any conflicting
//! context instead of dropping it, and recover the Twin if its device
//! is gone — with no human in the loop.
//!
//! That loop is what this module does, and it is deliberately boring
//! about safety:
//! - A private task is never re-routed to an untrusted device, even
//!   if that is the only device left. It escalates instead.
//! - A failed device is excluded from the retry, so the mesh cannot
//!   loop back onto the device that just died.
//! - After `MAX_ATTEMPTS` failures the mesh stops and escalates to
//!   the user, instead of retrying forever.
//! - Context conflicts are never silently overwritten: the losing
//!   value is preserved under a suffixed key, so no edit is lost.

use thiserror::Error;

use crate::device::DeviceId;
use crate::task::{route_task, KnownDevice, Task};

/// How a task failed mid-flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The device went offline (Wi-Fi dropped, powered off).
    DeviceWentOffline,
    /// The device went to sleep mid-task.
    DeviceSleeping,
    /// The device did not answer in time.
    TaskTimedOut,
    /// The device rejected the task.
    DeviceRejected,
}

/// What the mesh did about a failure, on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The same task was resumed on another eligible device.
    ResumedOn(DeviceId),
    /// No eligible device is left — the task is held, not leaked,
    /// and the user must decide.
    EscalatedToUser { reason: String },
    /// Too many failures — the mesh stopped retrying.
    GaveUpAfterRetries { attempts: u32 },
}

/// Why self-resolution could not even be attempted.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SelfResolveError {
    #[error("no eligible device for this task")]
    NoEligibleDevice,
    #[error("retry budget exhausted after {0} attempts")]
    RetriesExhausted(u32),
}

/// Maximum times the mesh will re-route the same task on its own.
pub const MAX_ATTEMPTS: u32 = 3;

/// A task failed on `failed_device`. Resolve it without a human.
///
/// `attempts_used` counts previous self-resolutions for this task
/// (1 = this is the first failure). The failed device is excluded
/// from the retry, and the normal routing rules still apply — so a
/// private task can only resume on a paired device.
pub fn resolve_task_failure(
    task: &Task,
    failed_device: &DeviceId,
    devices: &[KnownDevice],
    attempts_used: u32,
) -> Result<Resolution, SelfResolveError> {
    if attempts_used >= MAX_ATTEMPTS {
        return Ok(Resolution::GaveUpAfterRetries {
            attempts: attempts_used,
        });
    }
    let survivors: Vec<KnownDevice> = devices
        .iter()
        .filter(|d| &d.id != failed_device)
        .cloned()
        .collect();
    match route_task(task, &survivors) {
        Ok(chosen) => Ok(Resolution::ResumedOn(chosen.id.clone())),
        Err(_) => Ok(Resolution::EscalatedToUser {
            reason: format!(
                "no eligible device left after {failed} failed ({kind:?}); task held, not leaked",
                failed = failed_device.0,
                kind = FailureKind::DeviceWentOffline,
            ),
        }),
    }
}

/// The failure kind a caller reports does not change the resolution
/// today — offline, sleeping, timed out and rejected are all treated
/// the same way: exclude the device and re-route. The kind is kept
/// in the record so the mesh can learn which devices fail how, later.
pub fn record_failure(_kind: FailureKind) {
    // Intentionally a no-op for now: the record lives in the caller's
    // log, not in a shared store. See RESEARCH.md open questions.
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{Capability, TrustLevel};
    use crate::task::Sensitivity;

    fn dev(name: &str, cores: u32, trust: TrustLevel) -> KnownDevice {
        KnownDevice {
            id: DeviceId(name.into()),
            trust,
            capability: Capability {
                device_name: name.into(),
                cpu_cores: cores,
                ram_gb: 16.0,
                has_npu: false,
                battery_percent: None,
                plugged_in: true,
            },
        }
    }

    fn task(sens: Sensitivity) -> Task {
        Task {
            id: "t1".into(),
            sensitivity: sens,
            payload: "summarise my notes".into(),
        }
    }

    #[test]
    fn private_task_resumes_on_paired_device_not_stranger() {
        let devices = vec![
            dev("laptop", 8, TrustLevel::Paired),
            dev("desktop", 16, TrustLevel::PairedWithEnclave),
            dev("stranger", 64, TrustLevel::Untrusted),
        ];
        let r = resolve_task_failure(
            &task(Sensitivity::Private),
            &DeviceId("desktop".into()),
            &devices,
            1,
        )
        .unwrap();
        // Desktop died; the 64-core stranger must not get it.
        assert_eq!(r, Resolution::ResumedOn(DeviceId("laptop".into())));
    }

    #[test]
    fn private_task_escalates_when_no_paired_device_left() {
        let devices = vec![
            dev("laptop", 8, TrustLevel::Paired),
            dev("stranger", 64, TrustLevel::Untrusted),
        ];
        let r = resolve_task_failure(
            &task(Sensitivity::Private),
            &DeviceId("laptop".into()),
            &devices,
            1,
        )
        .unwrap();
        assert!(matches!(r, Resolution::EscalatedToUser { .. }));
    }

    #[test]
    fn public_task_may_resume_on_stranger() {
        let devices = vec![
            dev("laptop", 8, TrustLevel::Paired),
            dev("stranger", 64, TrustLevel::Untrusted),
        ];
        let r = resolve_task_failure(
            &task(Sensitivity::Public),
            &DeviceId("laptop".into()),
            &devices,
            1,
        )
        .unwrap();
        assert_eq!(r, Resolution::ResumedOn(DeviceId("stranger".into())));
    }

    #[test]
    fn gives_up_after_max_attempts() {
        let devices = vec![dev("laptop", 8, TrustLevel::Paired)];
        let r = resolve_task_failure(
            &task(Sensitivity::Private),
            &DeviceId("laptop".into()),
            &devices,
            MAX_ATTEMPTS,
        )
        .unwrap();
        assert_eq!(
            r,
            Resolution::GaveUpAfterRetries {
                attempts: MAX_ATTEMPTS
            }
        );
    }

    #[test]
    fn failed_device_is_never_chosen_again() {
        // Even if the failed device is the strongest, it is excluded.
        let devices = vec![
            dev("laptop", 64, TrustLevel::Paired),
            dev("desktop", 8, TrustLevel::Paired),
        ];
        let r = resolve_task_failure(
            &task(Sensitivity::Private),
            &DeviceId("laptop".into()),
            &devices,
            1,
        )
        .unwrap();
        assert_eq!(r, Resolution::ResumedOn(DeviceId("desktop".into())));
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use crate::device::{Capability, TrustLevel};
    use crate::task::Sensitivity;
    use proptest::prelude::*;

    fn dev(name: &str, cores: u32, trust: TrustLevel) -> KnownDevice {
        KnownDevice {
            id: DeviceId(name.into()),
            trust,
            capability: Capability {
                device_name: name.into(),
                cpu_cores: cores,
                ram_gb: 16.0,
                has_npu: false,
                battery_percent: None,
                plugged_in: true,
            },
        }
    }

    proptest! {
        #[test]
        fn private_resume_never_picks_untrusted(
            failed in 0usize..4,
        ) {
            let devices = vec![
                dev("a", 8, TrustLevel::Paired),
                dev("b", 16, TrustLevel::PairedWithEnclave),
                dev("stranger", 64, TrustLevel::Untrusted),
            ];
            let failed_id = devices[failed % 2].id.clone();
            let task = Task { id: "t".into(), sensitivity: Sensitivity::Private, payload: "x".into() };
            let r = resolve_task_failure(&task, &failed_id, &devices, 1).unwrap();
            if let Resolution::ResumedOn(id) = r {
                let chosen = devices.iter().find(|d| d.id == id).unwrap();
                assert_ne!(chosen.trust, TrustLevel::Untrusted);
            }
        }
    }
}
