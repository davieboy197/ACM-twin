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

    // 13. Keychain: the Twin key now lives in the OS keychain where
    //    one exists, else the encrypted-file fallback. This machine
    //    has no Secret Service, so the fallback is what runs — the
    //    same Argon2id + XChaCha20 encryption as step 7, via the
    //    keychain module. A real store is still unproven here.
    use acm_twin::keychain::{detect_backend, load_twin_keys_file, store_twin_keys_file};
    let backend = detect_backend();
    println!("\n13. Keychain storage backend: {backend:?}");
    let key_file = std::env::temp_dir().join("acm-demo-twin-keys.json");
    store_twin_keys_file(&key_file, "demo-passphrase", &export).unwrap();
    let restored_export = load_twin_keys_file(&key_file, "demo-passphrase").unwrap();
    println!(
        "    file fallback round-trips: {}",
        restored_export.manifest.verify().is_ok()
    );
    println!(
        "    wrong passphrase fails: {}",
        load_twin_keys_file(&key_file, "wrong-passphrase").is_err()
    );
    assert!(restored_export.manifest.verify().is_ok());
    assert!(load_twin_keys_file(&key_file, "wrong-passphrase").is_err());
    let _ = std::fs::remove_file(&key_file);

    // 14. Revocation: the desktop is reported stolen. The Twin signs
    //    a revocation into Twin Memory, the paired list is pruned,
    //    and the router refuses the desktop from then on — even if
    //    an old (pre-revocation) manifest is replayed.
    use acm_twin::revocation::{
        apply_revocations, refuse_task_from, store_revocation, RevocationList,
    };
    use acm_twin::TwinMemoryStore;
    use std::time::{SystemTime, UNIX_EPOCH};
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let paired_devices = vec![
        PairedDevice::new(DeviceId("laptop".into()), TrustLevel::Paired, "laptop"),
        PairedDevice::new(
            DeviceId("desktop".into()),
            TrustLevel::PairedWithEnclave,
            "desktop",
        ),
    ];
    let mut mem_store = TwinMemoryStore::new(&twin);
    store_revocation(
        &mut mem_store,
        &twin,
        Some(&DeviceId("desktop".into())),
        None,
        now_secs,
        "stolen",
        &DeviceId("laptop".into()),
    )
    .unwrap();
    let (rev_list, rejected) =
        RevocationList::collect_from_store(&mem_store, &twin.verifying_key());
    let (kept, rev_report) = apply_revocations(&paired_devices, &rev_list);
    println!("\n14. Revocation: desktop reported stolen");
    println!(
        "    revocations collected: {}, rejected: {}",
        rev_list.len(),
        rejected.len()
    );
    println!(
        "    paired devices kept: {}, dropped: {}",
        kept.len(),
        rev_report.dropped.len()
    );
    println!(
        "    router refuses desktop: {}",
        refuse_task_from(&rev_list, &DeviceId("desktop".into()), None).is_err()
    );
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].device_id.0, "laptop");
    assert!(refuse_task_from(&rev_list, &DeviceId("desktop".into()), None).is_err());

    // 15. Presence attestation: the laptop in the room verifies its
    //    owner with the OS biometric and signs an attestation. The
    //    desktop trusts it because the laptop is paired — not
    //    because it saw a face. (The demo stands in for the OS
    //    gate: the real gate is `keychain::BiometricGate`, and the
    //    only implementation here is the `NoBiometrics` stub, so
    //    the check below is the caller-supplied proof, as the
    //    module is designed to take it.)
    use acm_twin::attestation::{
        issue_attestation, verify_attestation, LocalOwnerCheck, Proximity,
    };
    let check = LocalOwnerCheck::new("os-biometric", now_secs);
    let proximity = Proximity::new(DeviceId("laptop".into()), &twin.twin_id().0, "iroh");
    let att = issue_attestation(&twin, &twin.twin_id(), &check, &proximity, now_secs, 300).unwrap();
    println!("\n15. Presence attestation (laptop vouches for its owner)");
    println!(
        "    verifies for a paired device: {}",
        verify_attestation(&att, &paired_devices, &[], now_secs).is_ok()
    );
    let stale = issue_attestation(
        &twin,
        &twin.twin_id(),
        &LocalOwnerCheck::new("os-biometric", now_secs - 200),
        &proximity,
        now_secs - 200,
        60,
    )
    .unwrap();
    println!(
        "    expired attestation refused: {}",
        verify_attestation(&stale, &paired_devices, &[], now_secs).is_err()
    );
    assert!(verify_attestation(&att, &paired_devices, &[], now_secs).is_ok());
    assert!(verify_attestation(&stale, &paired_devices, &[], now_secs).is_err());

    // 16. Twin Memory sync (Loro CRDT): two devices of the same Twin
    //    exchange updates in-process and converge. A same-version
    //    conflict is reported, not silently resolved — each side
    //    keeps its own value until a higher version resolves it.
    //    (In-process only: a live exchange needs UDP, which this
    //    sandbox blocks, so the transport half is unproven here.)
    use acm_twin::sync::SyncedMemory;
    let mut mem_a = TwinMemoryStore::new(&twin);
    mem_a
        .set(
            &twin,
            "pref.tone",
            "warm",
            false,
            &DeviceId("laptop".into()),
        )
        .unwrap();
    let mut sync_a = SyncedMemory::from_store(&mem_a, &twin).unwrap();
    let mut sync_b = SyncedMemory::new(&twin);
    let bytes = sync_a.export_pending_updates().unwrap();
    let report_b = sync_b
        .apply_remote_updates(&bytes, TrustLevel::Paired)
        .unwrap();
    println!("\n16. Twin Memory sync (Loro CRDT, in-process exchange)");
    println!(
        "    device B applied {} entries from A",
        report_b.applied.len()
    );
    println!(
        "    B sees pref.tone: {:?}",
        sync_b.get("pref.tone").map(|e| e.value.clone())
    );
    assert_eq!(sync_b.get("pref.tone").unwrap().value, "warm");
    // Both edit the same key offline, same version, different values.
    mem_a
        .set(
            &twin,
            "pref.tone",
            "direct",
            false,
            &DeviceId("laptop".into()),
        )
        .unwrap();
    let entry_a2 = mem_a.get("pref.tone").unwrap().clone();
    sync_a.apply_local(&entry_a2).unwrap();
    let mut mem_b = TwinMemoryStore::new(&twin);
    mem_b
        .set(
            &twin,
            "pref.tone",
            "warm",
            false,
            &DeviceId("desktop".into()),
        )
        .unwrap();
    mem_b
        .set(
            &twin,
            "pref.tone",
            "cold",
            false,
            &DeviceId("desktop".into()),
        )
        .unwrap();
    let entry_b2 = mem_b.get("pref.tone").unwrap().clone();
    sync_b.apply_local(&entry_b2).unwrap();
    let bytes_a = sync_a.export_pending_updates().unwrap();
    let conflict_b = sync_b
        .apply_remote_updates(&bytes_a, TrustLevel::Paired)
        .unwrap();
    println!(
        "    same-version conflict reported on B: {:?}",
        conflict_b.conflicts
    );
    println!(
        "    B keeps its own value: {:?}",
        sync_b.get("pref.tone").map(|e| e.value.clone())
    );
    assert!(!conflict_b.conflicts.is_empty());
    assert_eq!(sync_b.get("pref.tone").unwrap().value, "cold");

    println!("\n=== demo complete ===");
}
