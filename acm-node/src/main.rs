use acm_core::{Capability, DeviceId, DeviceIdentity, TrustLevel};
use acm_twin::{PairedDevice, TwinContext, TwinIdentity, TwinProfile};

fn main() {
    // Phase 0 device identity, as before.
    let identity = DeviceIdentity::generate();
    let cap = Capability {
        device_name: "this-device".into(),
        cpu_cores: 8,
        ram_gb: 16.0,
        has_npu: false,
        battery_percent: None,
        plugged_in: true,
    };
    let signed = identity
        .sign_capability(cap)
        .expect("signing should succeed");
    signed.verify().expect("own signature should verify");
    println!("device id: {}", signed.device_id.0);
    println!("signed capability verified");

    // The Cognitive Twin.
    let twin = TwinIdentity::generate();
    let mut context = TwinContext::new();
    context.set("pref.tone", "warm");
    context.set("fact.home_city", "Hometown");
    context.set("project.acm.phase", "0");

    let devices = vec![PairedDevice::new(
        DeviceId("this-device".into()),
        TrustLevel::Paired,
        "this device",
    )];

    let manifest = twin
        .sign_manifest(TwinProfile::new("Alex"), context, devices)
        .expect("twin signing should succeed");
    manifest.verify().expect("twin manifest should verify");
    manifest
        .verify_recovery()
        .expect("recovery signature should verify");

    println!("twin id: {}", manifest.twin_id.0);
    println!("twin manifest verified");
    println!("twin context entries: {}", manifest.context.entries.len());
    println!("twin paired devices: {}", manifest.devices.len());
}
