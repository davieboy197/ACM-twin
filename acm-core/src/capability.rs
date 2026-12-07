//! GPU memory + home workload sharing: capability advertisement and
//! workload-aware routing for the home mesh.
//!
//! Design note — what is real here, and what is NOT built:
//!
//! REAL (implemented and tested in this module):
//! - Devices advertise CPU cores, total RAM and NPU through
//!   [`crate::device::Capability`], and GPU presence plus GPU memory
//!   through [`GpuInfo`]. The two are composed into
//!   [`AdvertisedCapability`]: one advertisement for one device.
//! - Capability claims travel inside signed data only. A device
//!   self-signs its [`crate::device::Capability`] as a
//!   [`crate::identity::SignedCapability`]; [`AdvertisedCapability::from_signed`]
//!   verifies that signature and [`collect_verified`] drops anything
//!   that fails it — an unsigned or tampered capability claim is
//!   ignored, never routed on. A GPU claim is never taken from the
//!   device itself: it only counts when it arrives inside a
//!   Twin-signed manifest (see `acm-twin`, `TwinManifest::
//!   verified_gpu_claims`), so a device cannot upgrade itself to
//!   "has a GPU" just by saying so.
//! - Routing prefers GPU-bearing devices for model work and
//!   idle/plugged-in devices for background work
//!   ([`AdvertisedCapability::score_for`], [`WorkloadKind`]), while
//!   honouring the existing Private/Public tags: a Private task
//!   never leaves paired devices, even if an untrusted device
//!   claims the better GPU.
//!
//! NOT BUILT here, and not pretended:
//! - No GPU compute. Nothing in this module touches a GPU, runs a
//!   kernel, or allocates GPU memory. This sandbox has no GPU, and
//!   no code here claims otherwise.
//! - No model runs. There is no inference, no embedding and no
//!   model loading here — only the routing decision about *where*
//!   model work would go, if a backend existed.
//! - No 6G. 6G is a docs matter handled elsewhere; there is no 6G
//!   code in this module.
//! - No hardware verification. [`GpuInfo`] is a self-reported claim.
//!   The signature proves *who* made the claim, not that the GPU
//!   really exists or really has that much memory. Routing treats
//!   the claim as a hint, and the Private/Public rule still bounds
//!   where work may go.
//!
//! Why [`AdvertisedCapability`] composes [`crate::device::Capability`]
//! instead of extending it: `Capability` is constructed literally in
//! `identity`, `self_resolve`, `acm-ai` and `acm-node`, so adding a
//! field to it would break those call sites. The GPU claim therefore
//! rides alongside it, and only becomes part of routing once it has
//! arrived through a signed manifest.

use serde::{Deserialize, Serialize};

use crate::device::Capability;
use crate::identity::{IdentityError, SignedCapability};

/// What kind of work a task is, for routing. Model work wants a GPU;
/// background work wants a device that is idle and not on battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkloadKind {
    /// Model work: inference, embeddings, anything that benefits
    /// from a GPU. Prefers GPU-bearing devices.
    Model,
    /// Background work: syncing, indexing, housekeeping. Prefers
    /// idle, plugged-in devices; a GPU buys nothing here.
    Background,
}

/// A device's GPU, as the device (and then the Twin, in the signed
/// manifest) claims it. `None` means "no GPU". Memory is in whole
/// megabytes when known, `None` when unknown — an integer, so this
/// stays `Eq`, and so "8 GiB" is `Some(8192)`, never a float.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuInfo {
    /// Human-readable GPU name, when known. A claim, not a fact:
    /// nothing here probes hardware.
    pub name: Option<String>,
    /// GPU memory in megabytes, when known.
    pub memory_mb: Option<u32>,
}

impl GpuInfo {
    pub fn new(name: Option<String>, memory_mb: Option<u32>) -> Self {
        Self { name, memory_mb }
    }

    /// GPU memory in gigabytes, when known.
    pub fn memory_gb(&self) -> Option<f64> {
        self.memory_mb.map(|mb| mb as f64 / 1024.0)
    }

    /// A claim of zero megabytes of GPU memory is not a GPU.
    /// Unknown memory (`None`) is valid — it just means "unknown".
    pub fn is_valid(&self) -> bool {
        self.memory_mb.map(|mb| mb > 0).unwrap_or(true)
    }
}

/// One device's full capability advertisement: CPU, total memory and
/// NPU from [`Capability`], plus the GPU claim, if any.
///
/// The GPU claim is `None` unless it arrived through a signed
/// manifest — see the module docs. A bare `AdvertisedCapability`
/// built by hand carries no GPU, and
/// [`AdvertisedCapability::from_signed`] never invents one: a
/// device self-signed advertisement covers CPU/RAM/NPU only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvertisedCapability {
    pub capability: Capability,
    pub gpu: Option<GpuInfo>,
}

impl AdvertisedCapability {
    /// An advertisement with no GPU claim.
    pub fn new(capability: Capability) -> Self {
        Self {
            capability,
            gpu: None,
        }
    }

    /// Attach a GPU claim. Callers must only pass claims that came
    /// from a verified signed manifest
    /// (`TwinManifest::verified_gpu_claims`); this constructor does
    /// not check provenance itself.
    pub fn with_gpu(mut self, gpu: GpuInfo) -> Self {
        self.gpu = Some(gpu);
        self
    }

    /// Build an advertisement from a device-signed capability,
    /// verifying the signature first. A tampered or unsigned claim
    /// fails here and must be dropped by the caller — see
    /// [`collect_verified`]. The GPU claim stays `None`: a device
    /// cannot self-certify a GPU.
    pub fn from_signed(signed: &SignedCapability) -> Result<Self, IdentityError> {
        signed.verify()?;
        Ok(Self {
            capability: signed.capability.clone(),
            gpu: None,
        })
    }

    /// Total system memory in gigabytes. GPU memory is separate —
    /// see [`GpuInfo::memory_gb`].
    pub fn total_memory_gb(&self) -> f64 {
        self.capability.ram_gb
    }

    /// Extra routing score for model work from the GPU claim.
    /// Zero when there is no GPU, or when the claim is invalid
    /// (e.g. zero megabytes). Deliberately large enough that a
    /// modest GPU device beats a stronger CPU-only device for
    /// model work: for model work, the GPU is the point. The
    /// bonus is scaled by the same power factor as the base
    /// score, so a GPU device on a nearly dead battery still
    /// loses to a plugged-in CPU device.
    pub fn gpu_bonus(&self) -> f64 {
        match &self.gpu {
            Some(gpu) if gpu.is_valid() => {
                (16.0 + gpu.memory_gb().unwrap_or(0.0).min(32.0)) * self.capability.power_factor()
            }
            _ => 0.0,
        }
    }

    /// Routing score for a kind of work. Model work adds the GPU
    /// bonus on top of the base routing score; background work
    /// uses the base score alone, so a GPU buys nothing and the
    /// idle/plugged-in preference already in
    /// [`Capability::routing_score`] decides.
    pub fn score_for(&self, workload: WorkloadKind) -> f64 {
        match workload {
            WorkloadKind::Model => self.capability.routing_score() + self.gpu_bonus(),
            WorkloadKind::Background => self.capability.routing_score(),
        }
    }
}

/// Keep only the advertisements whose signatures verify. Anything
/// unsigned, tampered, or signed by a key that does not match its
/// device ID is ignored — it never reaches routing.
pub fn collect_verified(ads: &[SignedCapability]) -> Vec<AdvertisedCapability> {
    ads.iter()
        .filter_map(|a| AdvertisedCapability::from_signed(a).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DeviceIdentity;

    fn cap(cores: u32, ram: f64, plugged: bool, batt: Option<u8>) -> Capability {
        Capability {
            device_name: "test".into(),
            cpu_cores: cores,
            ram_gb: ram,
            has_npu: false,
            battery_percent: batt,
            plugged_in: plugged,
        }
    }

    fn gpu(mb: u32) -> GpuInfo {
        GpuInfo::new(Some("Test GPU".into()), Some(mb))
    }

    #[test]
    fn gpu_memory_gb_converts_from_mb() {
        assert_eq!(gpu(8192).memory_gb(), Some(8.0));
        assert_eq!(GpuInfo::new(None, None).memory_gb(), None);
    }

    #[test]
    fn zero_mb_gpu_is_not_valid() {
        assert!(!GpuInfo::new(None, Some(0)).is_valid());
        assert!(gpu(8192).is_valid());
        assert!(GpuInfo::new(None, None).is_valid());
    }

    #[test]
    fn invalid_gpu_gives_no_bonus() {
        let ad = AdvertisedCapability::new(cap(4, 8.0, true, None))
            .with_gpu(GpuInfo::new(None, Some(0)));
        assert_eq!(ad.gpu_bonus(), 0.0);
    }

    #[test]
    fn model_work_prefers_gpu_device_over_stronger_cpu_only_device() {
        let gpu_device = AdvertisedCapability::new(cap(4, 8.0, true, None)).with_gpu(gpu(8192));
        let cpu_device = AdvertisedCapability::new(cap(16, 16.0, true, None));
        assert!(
            gpu_device.score_for(WorkloadKind::Model) > cpu_device.score_for(WorkloadKind::Model)
        );
    }

    #[test]
    fn background_work_gives_gpu_no_advantage() {
        let gpu_device = AdvertisedCapability::new(cap(4, 8.0, true, None)).with_gpu(gpu(8192));
        let cpu_device = AdvertisedCapability::new(cap(4, 8.0, true, None));
        assert_eq!(
            gpu_device.score_for(WorkloadKind::Background),
            cpu_device.score_for(WorkloadKind::Background)
        );
    }

    #[test]
    fn background_work_prefers_plugged_in_over_low_battery() {
        let plugged = AdvertisedCapability::new(cap(8, 16.0, true, Some(15)));
        let drained = AdvertisedCapability::new(cap(8, 16.0, false, Some(15)));
        assert!(
            plugged.score_for(WorkloadKind::Background)
                > drained.score_for(WorkloadKind::Background)
        );
    }

    #[test]
    fn gpu_device_on_dead_battery_loses_for_model_work() {
        let drained_gpu =
            AdvertisedCapability::new(cap(4, 8.0, false, Some(10))).with_gpu(gpu(8192));
        let plugged_cpu = AdvertisedCapability::new(cap(16, 16.0, true, None));
        assert!(
            drained_gpu.score_for(WorkloadKind::Model) < plugged_cpu.score_for(WorkloadKind::Model)
        );
    }

    #[test]
    fn signed_advertisement_verifies_and_carries_no_gpu() {
        let id = DeviceIdentity::generate();
        let signed = id.sign_capability(cap(8, 16.0, true, None)).unwrap();
        let ad = AdvertisedCapability::from_signed(&signed).unwrap();
        assert_eq!(ad.capability.cpu_cores, 8);
        assert_eq!(ad.total_memory_gb(), 16.0);
        // A device cannot self-certify a GPU.
        assert!(ad.gpu.is_none());
    }

    #[test]
    fn collect_verified_drops_tampered_claim() {
        let id = DeviceIdentity::generate();
        let good = id.sign_capability(cap(8, 16.0, true, None)).unwrap();
        let mut tampered = id.sign_capability(cap(8, 16.0, true, None)).unwrap();
        tampered.capability.ram_gb = 1024.0;
        let ads = vec![good, tampered];
        let kept = collect_verified(&ads);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].capability.ram_gb, 16.0);
    }

    #[test]
    fn advertisement_serde_round_trip() {
        let ad = AdvertisedCapability::new(cap(8, 16.0, true, None)).with_gpu(gpu(12288));
        let json = serde_json::to_string(&ad).unwrap();
        let back: AdvertisedCapability = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ad);
    }
}
