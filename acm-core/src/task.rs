use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::device::{Capability, DeviceId, TrustLevel};

#[derive(Debug, Error, PartialEq)]
pub enum TaskError {
    #[error("no eligible device for this task")]
    NoEligibleDevice,
}

/// Private tasks must never leave paired, owned devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sensitivity {
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub sensitivity: Sensitivity,
    pub payload: String,
}

/// A device the router knows about, with its trust level.
#[derive(Debug, Clone)]
pub struct KnownDevice {
    pub id: DeviceId,
    pub trust: TrustLevel,
    pub capability: Capability,
}

/// Pick the best device for a task.
/// - Private tasks: only paired devices are eligible.
/// - Public tasks: any device is eligible, including untrusted ones.
///
/// Returns the device with the highest routing score among eligible devices.
pub fn route_task<'a>(
    task: &Task,
    devices: &'a [KnownDevice],
) -> Result<&'a KnownDevice, TaskError> {
    devices
        .iter()
        .filter(|d| match task.sensitivity {
            Sensitivity::Private => d.trust != TrustLevel::Untrusted,
            Sensitivity::Public => true,
        })
        .max_by(|a, b| {
            a.capability
                .routing_score()
                .partial_cmp(&b.capability.routing_score())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .ok_or(TaskError::NoEligibleDevice)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            payload: "hello".into(),
        }
    }

    #[test]
    fn private_task_never_routes_to_untrusted() {
        let devices = vec![
            dev("stranger", 64, TrustLevel::Untrusted), // much stronger
            dev("my-laptop", 8, TrustLevel::Paired),
        ];
        let chosen = route_task(&task(Sensitivity::Private), &devices).unwrap();
        assert_eq!(chosen.id, DeviceId("my-laptop".into()));
    }

    #[test]
    fn public_task_can_route_to_untrusted() {
        let devices = vec![dev("stranger", 64, TrustLevel::Untrusted)];
        let chosen = route_task(&task(Sensitivity::Public), &devices).unwrap();
        assert_eq!(chosen.id, DeviceId("stranger".into()));
    }

    #[test]
    fn no_devices_is_an_error() {
        let devices: Vec<KnownDevice> = vec![];
        assert_eq!(
            route_task(&task(Sensitivity::Public), &devices).unwrap_err(),
            TaskError::NoEligibleDevice
        );
    }

    #[test]
    fn private_task_with_only_untrusted_devices_is_an_error() {
        let devices = vec![dev("stranger", 64, TrustLevel::Untrusted)];
        assert_eq!(
            route_task(&task(Sensitivity::Private), &devices).unwrap_err(),
            TaskError::NoEligibleDevice
        );
    }
}

/// Property tests: invariants that must hold for *random* inputs, not
/// just the hand-picked examples above. This is the part researchers
/// can actually check — if an invariant fails, proptest shrinks the
/// input to the smallest failing case.
#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn arb_trust() -> impl Strategy<Value = TrustLevel> {
        prop_oneof![
            Just(TrustLevel::Untrusted),
            Just(TrustLevel::Paired),
            Just(TrustLevel::PairedWithEnclave),
        ]
    }

    fn arb_device() -> impl Strategy<Value = KnownDevice> {
        (1u32..64, 1.0f64..64.0, any::<bool>(), arb_trust()).prop_map(|(cores, ram, npu, trust)| {
            KnownDevice {
                id: DeviceId(format!("dev-{cores}-{ram:.0}-{npu}")),
                trust,
                capability: Capability {
                    device_name: "prop".into(),
                    cpu_cores: cores,
                    ram_gb: ram,
                    has_npu: npu,
                    battery_percent: None,
                    plugged_in: true,
                },
            }
        })
    }

    proptest! {
        #[test]
        fn private_task_never_picks_untrusted(
            devices in prop::collection::vec(arb_device(), 0..8),
        ) {
            let task = Task { id: "t".into(), sensitivity: Sensitivity::Private, payload: "x".into() };
            match route_task(&task, &devices) {
                Ok(chosen) => assert_ne!(chosen.trust, TrustLevel::Untrusted),
                Err(TaskError::NoEligibleDevice) => {
                    // Only legal when no paired device exists.
                    assert!(devices.iter().all(|d| d.trust == TrustLevel::Untrusted));
                }
            }
        }

        #[test]
        fn public_task_picks_highest_score_when_any_device_exists(
            devices in prop::collection::vec(arb_device(), 1..8),
        ) {
            let task = Task { id: "t".into(), sensitivity: Sensitivity::Public, payload: "x".into() };
            let chosen = route_task(&task, &devices).unwrap();
            let best = devices.iter()
                .map(|d| d.capability.routing_score())
                .fold(f64::NEG_INFINITY, f64::max);
            assert!((chosen.capability.routing_score() - best).abs() < 1e-9);
        }

        #[test]
        fn routing_score_is_always_finite_and_non_negative(
            cores in 1u32..64, ram in 1.0f64..64.0, npu in any::<bool>(),
        ) {
            let cap = Capability {
                device_name: "prop".into(),
                cpu_cores: cores,
                ram_gb: ram,
                has_npu: npu,
                battery_percent: None,
                plugged_in: true,
            };
            let score = cap.routing_score();
            assert!(score.is_finite() && score >= 0.0);
        }
    }
}
