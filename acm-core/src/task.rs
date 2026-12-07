use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::capability::{AdvertisedCapability, GpuInfo, WorkloadKind};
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

/// Route with a workload preference: model work prefers GPU-bearing
/// devices, background work prefers idle/plugged-in devices and
/// gives a GPU no advantage.
///
/// The trust rule is identical to [`route_task`]: Private tasks only
/// ever go to paired devices — even if an untrusted device claims
/// the better GPU. Public tasks may go anywhere.
///
/// `gpu_claims` is the list of GPU claims for these devices, joined
/// by device ID. It must only contain claims that arrived through a
/// verified signed manifest (`TwinManifest::verified_gpu_claims` in
/// `acm-twin`); a claim that is not in this list is treated as "no
/// GPU". There is no path here for an unsigned GPU claim to reach
/// routing.
pub fn route_task_for_workload<'a>(
    task: &Task,
    workload: WorkloadKind,
    devices: &'a [KnownDevice],
    gpu_claims: &[(DeviceId, GpuInfo)],
) -> Result<&'a KnownDevice, TaskError> {
    devices
        .iter()
        .filter(|d| match task.sensitivity {
            Sensitivity::Private => d.trust != TrustLevel::Untrusted,
            Sensitivity::Public => true,
        })
        .max_by(|a, b| {
            workload_score(a, workload, gpu_claims)
                .partial_cmp(&workload_score(b, workload, gpu_claims))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .ok_or(TaskError::NoEligibleDevice)
}

/// One device's score for a kind of work: its advertised capability
/// plus the GPU claim for it, if any verified claim exists.
fn workload_score(
    device: &KnownDevice,
    workload: WorkloadKind,
    gpu_claims: &[(DeviceId, GpuInfo)],
) -> f64 {
    let gpu = gpu_claims
        .iter()
        .find(|(id, _)| id == &device.id)
        .map(|(_, gpu)| gpu.clone());
    let mut ad = AdvertisedCapability::new(device.capability.clone());
    if let Some(gpu) = gpu {
        ad = ad.with_gpu(gpu);
    }
    ad.score_for(workload)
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

    fn gpu_claim(name: &str, mb: u32) -> (DeviceId, GpuInfo) {
        (
            DeviceId(name.into()),
            GpuInfo::new(Some("Test GPU".into()), Some(mb)),
        )
    }

    #[test]
    fn model_work_prefers_gpu_device_over_stronger_cpu_only_device() {
        let devices = vec![
            dev("gpu-box", 4, TrustLevel::Paired),
            dev("cpu-box", 16, TrustLevel::Paired),
        ];
        let claims = vec![gpu_claim("gpu-box", 8192)];
        let chosen = route_task_for_workload(
            &task(Sensitivity::Public),
            WorkloadKind::Model,
            &devices,
            &claims,
        )
        .unwrap();
        assert_eq!(chosen.id, DeviceId("gpu-box".into()));
    }

    #[test]
    fn background_work_prefers_strong_cpu_and_ignores_gpu() {
        let devices = vec![
            dev("gpu-box", 4, TrustLevel::Paired),
            dev("cpu-box", 16, TrustLevel::Paired),
        ];
        let claims = vec![gpu_claim("gpu-box", 8192)];
        let chosen = route_task_for_workload(
            &task(Sensitivity::Public),
            WorkloadKind::Background,
            &devices,
            &claims,
        )
        .unwrap();
        assert_eq!(chosen.id, DeviceId("cpu-box".into()));
    }

    #[test]
    fn private_model_task_never_goes_to_untrusted_gpu_device() {
        let devices = vec![
            dev("stranger", 4, TrustLevel::Untrusted), // claims the big GPU
            dev("my-laptop", 8, TrustLevel::Paired),
        ];
        let claims = vec![gpu_claim("stranger", 24576)];
        let chosen = route_task_for_workload(
            &task(Sensitivity::Private),
            WorkloadKind::Model,
            &devices,
            &claims,
        )
        .unwrap();
        assert_eq!(chosen.id, DeviceId("my-laptop".into()));
    }

    #[test]
    fn public_model_task_may_use_untrusted_gpu_device() {
        let devices = vec![dev("stranger", 4, TrustLevel::Untrusted)];
        let claims = vec![gpu_claim("stranger", 8192)];
        let chosen = route_task_for_workload(
            &task(Sensitivity::Public),
            WorkloadKind::Model,
            &devices,
            &claims,
        )
        .unwrap();
        assert_eq!(chosen.id, DeviceId("stranger".into()));
    }

    #[test]
    fn model_work_without_gpu_claims_routes_like_plain_routing() {
        let devices = vec![
            dev("a", 4, TrustLevel::Paired),
            dev("b", 16, TrustLevel::Paired),
        ];
        let chosen = route_task_for_workload(
            &task(Sensitivity::Public),
            WorkloadKind::Model,
            &devices,
            &[],
        )
        .unwrap();
        assert_eq!(chosen.id, DeviceId("b".into()));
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
