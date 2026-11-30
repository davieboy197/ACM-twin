//! Two-device Twin demo: run with `cargo run -p acm-node --bin demo`
//!
//! Scenario, in order:
//! 1. A Twin is created, with context and two paired devices.
//! 2. A private task is routed — it must go to a paired device, never
//!    to a stronger untrusted one.
//! 3. An attacker tampers with the Twin manifest — verification fails.
//! 4. Two devices edit the same context entry offline — merge reports
//!    a conflict instead of silently losing one side.
//! 5. The main Twin key is "lost" — the recovery key reissues a new Twin.

use acm_core::{
    route_task, Capability, DeviceId, DeviceIdentity, KnownDevice, Sensitivity, Task, TrustLevel,
};
use acm_twin::{PairedDevice, TwinContext, TwinIdentity, TwinProfile};

fn cap(name: &str, cores: u32, ram: f64, npu: bool) -> Capability {
    Capability {
        device_name: name.into(),
        cpu_cores: cores,
        ram_gb: ram,
        has_npu: npu,
        battery_percent: None,
        plugged_in: true,
    }
}

fn main() {
    println!("=== ACM Twin demo: two devices, one Twin ===\n");

    // 1. Twin + devices
    let twin = TwinIdentity::generate();
    let mut context = TwinContext::new();
    context.set("pref.tone", "warm");
    context.set("fact.home_city", "Harlow");
    let devices = vec![
        PairedDevice::new(DeviceId("laptop".into()), TrustLevel::Paired, "laptop"),
        PairedDevice::new(
            DeviceId("desktop".into()),
            TrustLevel::PairedWithEnclave,
            "desktop",
        ),
    ];
    let manifest = twin
        .sign_manifest(TwinProfile::new("David"), context.clone(), devices)
        .unwrap();
    println!("1. Twin created: {}", manifest.twin_id.0);
    println!("   manifest verifies: {}", manifest.verify().is_ok());
    println!(
        "   recovery verifies: {}",
        manifest.verify_recovery().is_ok()
    );

    // 2. Routing: a 64-core stranger vs an 8-core paired laptop.
    let known = vec![
        KnownDevice {
            id: DeviceId("stranger".into()),
            trust: TrustLevel::Untrusted,
            capability: cap("stranger", 64, 128.0, true),
        },
        KnownDevice {
            id: DeviceId("laptop".into()),
            trust: TrustLevel::Paired,
            capability: cap("laptop", 8, 16.0, false),
        },
        KnownDevice {
            id: DeviceId("desktop".into()),
            trust: TrustLevel::PairedWithEnclave,
            capability: cap("desktop", 16, 32.0, true),
        },
    ];
    let private = Task {
        id: "private-1".into(),
        sensitivity: Sensitivity::Private,
        payload: "summarise my notes".into(),
    };
    let chosen = route_task(&private, &known).unwrap();
    println!("\n2. Private task routed to: {}", chosen.id.0);
    println!("   (stranger has 64 cores, but is untrusted — never chosen)");

    // 3. Tamper
    let mut tampered = manifest.clone();
    tampered.context.set("pref.tone", "cold");
    println!(
        "\n3. Tampered manifest verifies: {}",
        tampered.verify().is_ok()
    );
    println!("   expected: false — one changed byte breaks the signature");

    // 4. Context conflict
    let mut a = context.clone();
    let mut b = context.clone();
    a.set("pref.tone", "warm");
    b.set("pref.tone", "direct");
    // Both are now version 2, different values.
    let conflicts = a.merge(&b);
    println!("\n4. Offline edit conflict on merge: {conflicts:?}");
    println!("   local value kept: {:?}", a.get("pref.tone"));

    // 5. Recovery
    let recovery_private = twin.recovery_private_key_bytes();
    let new_twin = TwinIdentity::generate();
    let reissued = TwinIdentity::reissue_with_recovery(
        &recovery_private,
        &new_twin,
        TwinProfile::new("David"),
        context,
        vec![],
    )
    .unwrap();
    println!("\n5. Main key lost — Twin reissued by recovery key");
    println!("   new twin id: {}", reissued.twin_id.0);
    println!(
        "   recovery verifies: {}",
        reissued.verify_recovery().is_ok()
    );
    println!(
        "   main verify (expected false): {}",
        reissued.verify().is_ok()
    );

    // Bonus: device identity, as in Phase 0.
    let device = DeviceIdentity::generate();
    let signed = device
        .sign_capability(cap("this-device", 8, 16.0, false))
        .unwrap();
    println!(
        "\nDevice capability signed and verified: {}",
        signed.verify().is_ok()
    );
    println!("\n=== demo complete ===");
}
