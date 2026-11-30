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

use acm_core::{route_task, Capability, DeviceId, DeviceIdentity, KnownDevice, Task, TrustLevel};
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
    context.set("fact.home_city", "Hometown");
    let devices = vec![
        PairedDevice::new(DeviceId("laptop".into()), TrustLevel::Paired, "laptop"),
        PairedDevice::new(
            DeviceId("desktop".into()),
            TrustLevel::PairedWithEnclave,
            "desktop",
        ),
    ];
    let manifest = twin
        .sign_manifest(TwinProfile::new("Alex"), context.clone(), devices)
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
        TwinProfile::new("Alex"),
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

    // 6. Pairing, integrated from OpenDrop / TentaFlow: a 6-digit code
    //    both sides confirm, then a signed handshake.
    use acm_core::{fresh_nonce, PairingCode};
    use acm_net::PairingSession;
    let session = PairingSession::start();
    let shown = session.code_display().to_string();
    println!("\n6. Pairing code shown on both devices: {shown}");
    println!("   both sides confirm: {}", session.confirm(&shown).is_ok());
    let nonce = fresh_nonce();
    let handshake = PairingSession::answer_challenge(&device, &nonce);
    println!(
        "   signed handshake verifies: {}",
        PairingSession::verify_handshake(&handshake).is_ok()
    );
    let _ = PairingCode::generate();

    // 7. Encrypted export, integrated from colorful: Argon2id +
    //    XChaCha20-Poly1305. No private key leaves in the clear.
    use acm_twin::{EncryptedTwinExport, TwinExport};
    let export = TwinExport {
        signing_private_key: twin.signing_private_key_bytes(),
        recovery_private_key: twin.recovery_private_key_bytes(),
        manifest: manifest.clone(),
    };
    let encrypted = EncryptedTwinExport::encrypt(&export, "demo-passphrase").unwrap();
    let restored = encrypted.decrypt("demo-passphrase").unwrap();
    println!("\n7. Encrypted export (Argon2id + XChaCha20-Poly1305)");
    println!(
        "   decrypts with the right passphrase: {}",
        restored.manifest.verify().is_ok()
    );
    println!(
        "   wrong passphrase fails: {}",
        encrypted.decrypt("wrong-passphrase").is_err()
    );

    // 8. mDNS discovery, integrated from exo / TentaFlow: advertise
    //    this node on the LAN, then browse for ACM nodes.
    use acm_net::{discover_twins, register_twin_service};
    use mdns_sd::ServiceDaemon;
    use std::time::Duration;
    let daemon = ServiceDaemon::new().unwrap();
    match register_twin_service(&daemon, &device.device_id().0, 8090) {
        Ok(_) => {
            let found = discover_twins(&daemon, Duration::from_secs(2));
            println!("\n8. mDNS discovery on the LAN (_acm-twin._tcp)");
            println!("   nodes found in 2s: {}", found.len());
            for name in found {
                println!("   - {name}");
            }
        }
        Err(e) => {
            // This sandbox blocks multicast sockets; on a real LAN
            // this step registers and discovers. Not a code failure.
            println!("\n8. mDNS discovery on the LAN (_acm-twin._tcp)");
            println!("   not available in this sandbox: {e}");
            println!("   (works on a real LAN — see acm-net tests for the pairing logic)");
        }
    }

    // 9. Self-resolving: the desktop dies mid-task, nobody is
    //    watching — the mesh re-routes the same private task to the
    //    laptop on its own, never to the stranger, and stops after
    //    3 attempts instead of retrying forever.
    use acm_core::{resolve_task_failure, Resolution, MAX_ATTEMPTS};
    let r = resolve_task_failure(&private, &DeviceId("desktop".into()), &known, 1).unwrap();
    println!("\n9. Self-resolving: desktop died mid-task");
    println!("   resolution: {r:?}");
    println!("   max attempts before giving up: {MAX_ATTEMPTS}");
    assert_eq!(r, Resolution::ResumedOn(DeviceId("laptop".into())));

    // 10. Retry and continue on wake-up: the desktop wakes up again.
    //    The task was 6 of 10 steps done when it slept, so it
    //    continues from step 6 — not from the start. If the task
    //    had already resumed on the laptop, the woken desktop
    //    would not steal it.
    use acm_core::{on_wake_up, TaskCheckpoint, WakeUpDecision};
    let mut checkpoint = TaskCheckpoint::new("private-1", 10);
    checkpoint.advance(6);
    let desktop = &known[2];
    let wake = on_wake_up(&private, &checkpoint, desktop, None, &known);
    println!("\n10. Retry and continue on wake-up: desktop woke up");
    println!("    decision: {wake:?}");
    assert_eq!(
        wake,
        WakeUpDecision::ContinueOnWokenDevice {
            device: DeviceId("desktop".into()),
            checkpoint: checkpoint.clone(),
        }
    );
    let wake_steal = on_wake_up(
        &private,
        &checkpoint,
        desktop,
        Some(&DeviceId("laptop".into())),
        &known,
    );
    println!("    if laptop already resumed it: {wake_steal:?}");
    assert_eq!(
        wake_steal,
        WakeUpDecision::KeepOnCurrentDevice {
            device: DeviceId("laptop".into())
        }
    );

    // 11. AI integration: a private AI task is routed by the Twin
    //    first, then run on the chosen device. The 64-core stranger
    //    never sees the prompt, even though it is faster.
    use acm_ai::{run_ai_task, AiBackend, AiKind, AiTask, LocalBackend};
    use acm_core::task::Sensitivity;
    let ai = AiTask {
        id: "ai-1".into(),
        prompt: "Summarise the mesh report. Second sentence.".into(),
        sensitivity: Sensitivity::Private,
        kind: AiKind::Summarise,
        model: None,
    };
    let ai_result = run_ai_task(&ai, &known, &LocalBackend).unwrap();
    println!("\n11. AI task (private, local backend)");
    println!("    ran on: {}", ai_result.device.0);
    println!("    output: {}", ai_result.output);
    println!(
        "    checkpoint complete: {}",
        ai_result.checkpoint.is_complete()
    );
    assert_eq!(ai_result.device.0, "desktop");
    // Ollama, if it is running locally, is the real-model backend.
    // If it is not running, that is reported, not a crash.
    {
        use acm_ai::OllamaBackend;
        let ollama = OllamaBackend::local("qwen2.5:1.5b");
        match ollama.generate("Say hello in one sentence.") {
            Ok(text) => println!("    ollama (qwen2.5:1.5b): {text}"),
            Err(e) => println!("    ollama not running locally: {e}"),
        }
    }

    // 12. The full local AI assistant: conversation history +
    //    memory (RAG) + local model, routed by the Twin first.
    //    The user tells it something, it stores it as a memory,
    //    then a follow-up retrieves that memory and the answer
    //    is grounded in it — and the private turn still runs
    //    only on a paired device.
    use acm_ai::Assistant;
    // Sensitivity is already imported above, at step 11.
    let mut assistant = Assistant::new();
    let t1 = assistant
        .turn(
            "My favourite colour is blue.",
            "turn-1",
            Sensitivity::Private,
            &known,
            &LocalBackend,
        )
        .unwrap();
    println!("\n12. Full local AI assistant (conversation + memory + model)");
    println!("    turn 1 ran on: {}", t1.device.0);
    println!("    turn 1 answer: {}", t1.answer);
    println!("    memories stored: {}", assistant.memory.len());
    let t2 = assistant
        .turn(
            "What is my favourite colour?",
            "turn-2",
            Sensitivity::Private,
            &known,
            &LocalBackend,
        )
        .unwrap();
    println!("    turn 2 ran on: {}", t2.device.0);
    println!("    turn 2 memories used: {:?}", t2.memories_used);
    println!("    turn 2 answer: {}", t2.answer);
    assert_eq!(t2.device.0, "desktop");
    assert!(!t2.memories_used.is_empty());
    assert!(t2.answer.contains("blue"));
    assert_eq!(assistant.conversation.len(), 4);

    println!("\n=== demo complete ===");
}
