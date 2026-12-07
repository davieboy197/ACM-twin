use serde::{Deserialize, Serialize};

/// Stable identifier for a device, derived from its public key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub String);

/// How much we trust a paired device. Only paired devices should be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrustLevel {
    /// Not paired. Never receives private tasks.
    Untrusted,
    /// Paired, but with a device that has no hardware security module.
    Paired,
    /// Paired and has a hardware secure enclave.
    PairedWithEnclave,
}

/// What a device reports about itself: CPU, total memory, NPU, and
/// power state.
///
/// The GPU is advertised separately, in
/// [`crate::capability::AdvertisedCapability`]: this struct is
/// constructed literally in `identity`, `self_resolve`, `acm-ai`
/// and `acm-node`, so adding a field here would break those call
/// sites. The GPU claim rides alongside it and only counts once it
/// has arrived through a Twin-signed manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capability {
    pub device_name: String,
    pub cpu_cores: u32,
    pub ram_gb: f64,
    pub has_npu: bool,
    pub battery_percent: Option<u8>, // None = mains powered
    pub plugged_in: bool,
}

impl Capability {
    /// Total system memory in gigabytes, as advertised. GPU memory
    /// is separate — see `crate::capability::GpuInfo::memory_gb`.
    pub fn total_memory_gb(&self) -> f64 {
        self.ram_gb
    }

    /// True when the device is on mains power. Background work
    /// prefers mains-powered devices; see
    /// `crate::capability::AdvertisedCapability::score_for`.
    pub fn is_mains_powered(&self) -> bool {
        self.plugged_in
    }

    /// Power factor from the power state: mains power counts
    /// fully, a low battery counts for little. Routing multiplies
    /// scores by this, so a device on a nearly dead battery is
    /// never picked for real work, GPU or not.
    pub fn power_factor(&self) -> f64 {
        match (self.plugged_in, self.battery_percent) {
            (true, _) => 1.0,
            (false, Some(b)) if b >= 50 => 0.8,
            (false, Some(b)) if b >= 20 => 0.5,
            (false, Some(_)) => 0.1,
            (false, None) => 1.0,
        }
    }

    /// Rough single-number score used for routing. Not a benchmark.
    pub fn routing_score(&self) -> f64 {
        let base = self.cpu_cores as f64 * 1.0 + self.ram_gb * 0.5;
        let npu_bonus = if self.has_npu { 4.0 } else { 0.0 };
        (base + npu_bonus) * self.power_factor()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(cores: u32, ram: f64, npu: bool, batt: Option<u8>, plugged: bool) -> Capability {
        Capability {
            device_name: "test".into(),
            cpu_cores: cores,
            ram_gb: ram,
            has_npu: npu,
            battery_percent: batt,
            plugged_in: plugged,
        }
    }

    #[test]
    fn plugged_in_device_scores_higher_than_low_battery_same_hardware() {
        let plugged = cap(8, 16.0, false, Some(15), true);
        let drained = cap(8, 16.0, false, Some(15), false);
        assert!(plugged.routing_score() > drained.routing_score());
    }

    #[test]
    fn npu_increases_score() {
        let without = cap(8, 16.0, false, None, true);
        let with = cap(8, 16.0, true, None, true);
        assert!(with.routing_score() > without.routing_score());
    }

    #[test]
    fn total_memory_and_mains_accessors() {
        let c = cap(8, 16.0, false, None, true);
        assert_eq!(c.total_memory_gb(), 16.0);
        assert!(c.is_mains_powered());
        let battery = cap(8, 16.0, false, Some(80), false);
        assert!(!battery.is_mains_powered());
    }
}
