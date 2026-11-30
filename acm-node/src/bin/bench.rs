//! Measured benchmarks: run with `cargo run -p acm-node --bin bench --release`
//!
//! Prints real timings on this machine, in microseconds per operation.
//! These are prototype numbers, not a claim about the full ACM — they
//! measure only signing, verification, and routing, which are the
//! operations the Twin actually does in Phase 0.

use acm_core::{
    route_task, Capability, DeviceId, DeviceIdentity, KnownDevice, Sensitivity, Task, TrustLevel,
};
use acm_twin::{TwinContext, TwinIdentity, TwinProfile};
use std::time::Instant;

fn bench<F: FnMut()>(name: &str, iterations: u32, mut f: F) {
    // Warm up, then measure.
    for _ in 0..10 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        f();
    }
    let elapsed = start.elapsed();
    let us_per_op = elapsed.as_secs_f64() * 1_000_000.0 / f64::from(iterations);
    println!(
        "{name}: {iterations} ops in {:.2} ms — {us_per_op:.2} us/op ({:.0} ops/sec)",
        elapsed.as_secs_f64() * 1000.0,
        1_000_000.0 / us_per_op
    );
}

fn main() {
    println!("=== ACM Twin benchmarks (release build recommended) ===\n");

    let device = DeviceIdentity::generate();
    let cap = Capability {
        device_name: "bench".into(),
        cpu_cores: 8,
        ram_gb: 16.0,
        has_npu: false,
        battery_percent: None,
        plugged_in: true,
    };
    let signed = device.sign_capability(cap.clone()).unwrap();

    bench("device sign_capability", 1_000, || {
        let _ = device.sign_capability(cap.clone()).unwrap();
    });
    bench("device verify_capability", 1_000, || {
        signed.verify().unwrap();
    });

    let twin = TwinIdentity::generate();
    let mut context = TwinContext::new();
    context.set("pref.tone", "warm");
    let manifest = twin
        .sign_manifest(TwinProfile::new("David"), context.clone(), vec![])
        .unwrap();

    bench("twin sign_manifest", 1_000, || {
        let _ = twin
            .sign_manifest(TwinProfile::new("David"), context.clone(), vec![])
            .unwrap();
    });
    bench("twin verify_manifest", 1_000, || {
        manifest.verify().unwrap();
    });
    bench("twin verify_recovery", 1_000, || {
        manifest.verify_recovery().unwrap();
    });

    let devices: Vec<KnownDevice> = (0..8)
        .map(|i| KnownDevice {
            id: DeviceId(format!("dev-{i}")),
            trust: TrustLevel::Paired,
            capability: cap.clone(),
        })
        .collect();
    let task = Task {
        id: "t".into(),
        sensitivity: Sensitivity::Private,
        payload: "x".into(),
    };
    bench("route_task (8 devices)", 100_000, || {
        let _ = route_task(&task, &devices).unwrap();
    });

    // Integrated from OpenDrop / TentaFlow.
    use acm_core::{fresh_nonce, PairingCode};
    bench("pairing_code generate", 1_000, || {
        let _ = PairingCode::generate();
    });
    bench("signed handshake sign+verify", 1_000, || {
        let handshake = device.sign_nonce(&fresh_nonce());
        handshake.verify().unwrap();
    });

    // Integrated from colorful: Argon2id is deliberately slow.
    use acm_twin::{EncryptedTwinExport, TwinExport};
    let export = TwinExport {
        signing_private_key: twin.signing_private_key_bytes(),
        recovery_private_key: twin.recovery_private_key_bytes(),
        manifest: manifest.clone(),
    };
    let encrypted = EncryptedTwinExport::encrypt(&export, "bench-passphrase").unwrap();
    bench("encrypted export encrypt (Argon2id)", 10, || {
        let _ = EncryptedTwinExport::encrypt(&export, "bench-passphrase").unwrap();
    });
    bench("encrypted export decrypt (Argon2id)", 10, || {
        let _ = encrypted.decrypt("bench-passphrase").unwrap();
    });

    println!("\nNote: signing is Ed25519 over a small JSON payload.");
    println!("Routing is a linear scan — O(n) in devices, negligible at this scale.");
}
