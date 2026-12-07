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

    // 17. A2A handshake: the Twin's Agent Card, signed by the Twin
    //    key and derived from the signed manifest. A peer agent
    //    verifies the card against the Twin id it already
    //    authenticated over iroh — no HTTPS, no API key, no central
    //    server. (In-process exchange here: a live two-machine
    //    exchange needs UDP, which this sandbox blocks. The
    //    `node a2a-listen` / `node a2a-send` commands are the
    //    real-channel form for real hardware.)
    use acm_twin::{
        build_send_message_request, parse_send_message_response, sign_agent_card,
        verify_signed_card, A2aMessage, A2aServer, AgentCard, TaskState,
    };
    let card = AgentCard::from_manifest(&manifest).unwrap();
    let signed = sign_agent_card(&twin, &card).unwrap();
    println!("\n17. A2A handshake: signed Agent Card from the Twin manifest");
    println!(
        "    card verifies against its Twin id: {}",
        verify_signed_card(&signed, Some(&twin.twin_id().0)).is_ok()
    );
    let mut a2a_server = A2aServer::new();
    let a2a_message = A2aMessage::user_text("msg-1", "summarise my notes");
    let a2a_request = build_send_message_request("req-1", &a2a_message).unwrap();
    let a2a_response = a2a_server.handle_request(&a2a_request, &|prompt: &str| {
        Ok(format!("summary of: {prompt}"))
    });
    let a2a_task = parse_send_message_response(&a2a_response).unwrap();
    println!(
        "    one SendMessage in, one completed Task out: {:?}",
        a2a_task.status.state
    );
    assert!(verify_signed_card(&signed, Some(&twin.twin_id().0)).is_ok());
    assert_eq!(a2a_task.status.state, TaskState::Completed);

    // 18. MCP server: the Twin as an MCP server (protocol
    //    2025-06-18, stdio, no API key, no cloud). Every tool call
    //    passes the Twin gate first — a signed identity proof in
    //    `params._meta.twin_identity`. A call with no proof is
    //    refused before any tool runs.
    use acm_ai::mcp::McpServer;
    let mcp_device = DeviceIdentity::generate();
    let mcp_cap = cap("mcp-laptop", 8, 16.0, false);
    let mcp_known = vec![KnownDevice {
        id: mcp_device.device_id(),
        trust: TrustLevel::Paired,
        capability: mcp_cap.clone(),
    }];
    let mut mcp = McpServer::new(&manifest.twin_id.0, mcp_known);
    let init = mcp
        .handle_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"demo","version":"0.1.0"}}}"#,
            now_secs,
        )
        .unwrap();
    let proof = serde_json::to_value(mcp_device.sign_capability(mcp_cap.clone()).unwrap()).unwrap();
    let list = mcp
        .handle_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            now_secs,
        )
        .unwrap();
    let call = mcp
        .handle_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"twin_verify_identity","arguments":{{"signed_capability":{}}},"_meta":{{"twin_identity":{}}}}}}}"#,
                proof, proof
            ),
            now_secs,
        )
        .unwrap();
    let no_proof = mcp
        .handle_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"twin_verify_identity","arguments":{}}}"#,
            now_secs,
        )
        .unwrap();
    println!("\n18. MCP server for the Twin (stdio, behind the Twin gate)");
    println!(
        "    initialize answers protocol 2025-06-18: {}",
        init.contains("2025-06-18")
    );
    println!(
        "    tools/list exposes twin_verify_identity: {}",
        list.contains("twin_verify_identity")
    );
    println!(
        "    signed call verifies the identity: {}",
        call.contains("\"verified\":true")
    );
    println!(
        "    call with no proof refused (-32002): {}",
        no_proof.contains("-32002")
    );
    assert!(init.contains("2025-06-18"));
    assert!(list.contains("twin_verify_identity"));
    assert!(call.contains("\"verified\":true"));
    assert!(no_proof.contains("-32002"));

    // 19. Memory summarisation: a finished assistant turn is
    //    compressed into a signed Twin Memory entry (the
    //    claude-mem pattern) — summary plus key facts, versioned
    //    and signed by the Twin, merged through the normal trust
    //    rules. The entry is private and on-device, so it never
    //    leaves this machine for an untrusted peer.
    use acm_ai::summarise::TurnSummariser;
    let mut sum_store = TwinMemoryStore::new(&twin);
    let mut summariser = TurnSummariser::new(
        &twin,
        &mut sum_store,
        DeviceId("laptop".into()),
        true,
        TrustLevel::Paired,
    );
    let mut assistant2 = Assistant::new();
    let t_sum = assistant2
        .turn_summarised(
            "My name is Alex and I prefer warm light.",
            "turn-sum-1",
            Sensitivity::Private,
            &known,
            &LocalBackend,
            Some(&mut summariser),
        )
        .unwrap();
    drop(summariser);
    let sum_entry_present = sum_store.get("turn.summary.turn-sum-1").is_some();
    println!("\n19. Memory summarisation: turn compressed into a signed entry");
    println!(
        "    turn produced a summary report: {}",
        t_sum.summary_report.is_some()
    );
    println!("    signed entry stored: {}", sum_entry_present);
    println!(
        "    private entry never leaves for an untrusted peer: {}",
        !sum_store.can_leave_device("turn.summary.turn-sum-1", TrustLevel::Untrusted)
    );
    println!(
        "    the same entry may travel to a paired device: {}",
        sum_store.can_leave_device("turn.summary.turn-sum-1", TrustLevel::Paired)
    );
    // A fresh local write is OnDevice by default: pinned here,
    // it never leaves at all — not even for a paired device.
    sum_store
        .set(
            &twin,
            "note.local-only",
            "scribbled on this device",
            false,
            &DeviceId("laptop".into()),
        )
        .unwrap();
    println!(
        "    fresh local (OnDevice) entry never leaves, even paired: {}",
        !sum_store.can_leave_device("note.local-only", TrustLevel::Paired)
    );
    assert!(t_sum.summary_report.is_some());
    assert!(sum_entry_present);
    assert!(!sum_store.can_leave_device("turn.summary.turn-sum-1", TrustLevel::Untrusted));
    assert!(sum_store.can_leave_device("turn.summary.turn-sum-1", TrustLevel::Paired));
    assert!(!sum_store.can_leave_device("note.local-only", TrustLevel::Paired));

    // 20. GPU memory + home workload sharing: devices advertise
    //    capability, including a GPU claim carried inside the
    //    signed manifest — so the signature proves who claimed it.
    //    Model work prefers the GPU box; background work does not
    //    care about the GPU; and a Private task never goes to the
    //    untrusted stranger, even though it claims the biggest GPU.
    //    (Claims are self-reported — nothing here probes hardware
    //    or runs a model. No GPU exists in this sandbox.)
    use acm_core::capability::{GpuInfo, WorkloadKind};
    use acm_core::task::route_task_for_workload;
    let gpu_devices = vec![
        PairedDevice::new(DeviceId("gpu-box".into()), TrustLevel::Paired, "gpu-box")
            .with_gpu(GpuInfo::new(Some("Demo GPU".into()), Some(16384))),
        PairedDevice::new(
            DeviceId("desktop".into()),
            TrustLevel::PairedWithEnclave,
            "desktop",
        ),
    ];
    let gpu_manifest = twin
        .sign_manifest(
            TwinProfile::new("Alex"),
            manifest.context.clone(),
            gpu_devices,
        )
        .unwrap();
    let gpu_claims = gpu_manifest.verified_gpu_claims();
    let mut tampered_gpu = gpu_manifest.clone();
    tampered_gpu.context.set("pref.tone", "cold");
    println!("\n20. GPU capability + home workload routing");
    println!(
        "    verified GPU claims from the signed manifest: {}",
        gpu_claims.len()
    );
    println!(
        "    tampered manifest yields no claims: {}",
        tampered_gpu.verified_gpu_claims().is_empty()
    );
    let home_known = vec![
        KnownDevice {
            id: DeviceId("stranger-gpu".into()),
            trust: TrustLevel::Untrusted,
            capability: cap("stranger-gpu", 64, 128.0, true),
        },
        KnownDevice {
            id: DeviceId("desktop".into()),
            trust: TrustLevel::PairedWithEnclave,
            capability: cap("desktop", 16, 32.0, true),
        },
        KnownDevice {
            id: DeviceId("gpu-box".into()),
            trust: TrustLevel::Paired,
            capability: cap("gpu-box", 4, 8.0, false),
        },
    ];
    let home_gpu_claims = vec![
        (
            DeviceId("gpu-box".into()),
            GpuInfo::new(Some("Demo GPU".into()), Some(16384)),
        ),
        (
            DeviceId("stranger-gpu".into()),
            GpuInfo::new(Some("Stranger GPU".into()), Some(16384)),
        ),
    ];
    let model_task = Task {
        id: "model-1".into(),
        sensitivity: Sensitivity::Private,
        payload: "run the model".into(),
    };
    let model_choice = route_task_for_workload(
        &model_task,
        WorkloadKind::Model,
        &home_known,
        &home_gpu_claims,
    )
    .unwrap();
    let bg_choice = route_task_for_workload(
        &model_task,
        WorkloadKind::Background,
        &home_known,
        &home_gpu_claims,
    )
    .unwrap();
    println!("    model work routed to: {}", model_choice.id.0);
    println!("    background work routed to: {}", bg_choice.id.0);
    assert_eq!(gpu_claims.len(), 1);
    assert!(tampered_gpu.verified_gpu_claims().is_empty());
    assert_eq!(model_choice.id.0, "gpu-box");
    assert_eq!(bg_choice.id.0, "desktop");

    // 21. The complete assistant as the app uses it: the
    //    ChatSession the UI calls — persona, history, Twin Memory
    //    recall and the three tools in one object, with the Twin
    //    attached. The same session answers a chat turn, sets a
    //    reminder, remembers across a restart (state file + signed
    //    summaries in Twin Memory), and routes work.
    use acm_ai::{AiConfig, BackendKind, ChatRequest, ChatSession};
    let local_config = AiConfig {
        backend: Some(BackendKind::Local),
        ..AiConfig::default()
    };
    let chat_twin = TwinIdentity::from_private_keys(
        &twin.signing_private_key_bytes(),
        &twin.recovery_private_key_bytes(),
    )
    .unwrap();
    let chat_store = TwinMemoryStore::new(&chat_twin);
    let chat_state_path = std::env::temp_dir().join("acm-demo-chat-state.json");
    let _ = std::fs::remove_file(&chat_state_path);
    let mut session = ChatSession::new(
        local_config.clone(),
        known.clone(),
        DeviceId("desktop".into()),
    )
    .unwrap()
    .with_twin(chat_twin, chat_store)
    .with_state_path(chat_state_path.clone());
    session.restore_state().unwrap();
    println!("\n21. The complete assistant (ChatSession — what the UI calls)");
    println!(
        "    greeting: {}",
        session.greeting().lines().next().unwrap_or("")
    );
    let c1 = session
        .chat(ChatRequest::private(
            "My favourite colour is blue.",
            "demo-1",
        ))
        .unwrap();
    println!("    turn 1 ran on: {}", c1.device.as_ref().unwrap().0);
    println!("    turn 1 answer: {}", c1.answer);
    println!(
        "    turn 1 summary recorded: {}",
        c1.summary_report.is_some()
    );
    assert_eq!(c1.device.as_ref().unwrap().0, "desktop");
    assert!(c1.summary_report.is_some());
    // Restart: a new session, the same Twin store and state file.
    let chat_twin2 = TwinIdentity::from_private_keys(
        &twin.signing_private_key_bytes(),
        &twin.recovery_private_key_bytes(),
    )
    .unwrap();
    let chat_store2 = session.memory_store().unwrap().clone();
    let mut session2 = ChatSession::new(
        local_config.clone(),
        known.clone(),
        DeviceId("desktop".into()),
    )
    .unwrap()
    .with_twin(chat_twin2, chat_store2)
    .with_state_path(chat_state_path.clone());
    session2.restore_state().unwrap();
    let c2 = session2
        .chat(ChatRequest::private(
            "What is my favourite colour?",
            "demo-2",
        ))
        .unwrap();
    println!(
        "    turn 2 past summaries used: {:?}",
        c2.past_summaries_used
    );
    println!("    turn 2 memories used: {:?}", c2.memories_used);
    println!("    turn 2 answer: {}", c2.answer);
    assert!(c2.past_summaries_used.iter().any(|s| s.contains("blue")));
    assert!(c2.memories_used.iter().any(|m| m.contains("blue")));
    // The local backend's answer is a deterministic summary of the
    // prompt's first words (here, the persona prompt) — it does not
    // compose an answer from the recalled memory. A real model
    // would. What this step proves is the recall: the past summary
    // and the local memory carrying "blue" were both in context.
    // Tools need no model: a reminder, then routing.
    let c3 = session2
        .chat(ChatRequest::private(
            "Remind me to water the plants in 30 minutes",
            "demo-3",
        ))
        .unwrap();
    println!("    reminder tool: {:?} — {}", c3.tools_used, c3.answer);
    assert_eq!(c3.tools_used, vec!["reminder".to_string()]);
    let c4 = session2
        .chat(ChatRequest::private(
            "Which device should run this model summary?",
            "demo-4",
        ))
        .unwrap();
    println!("    routing tool: {:?} — {}", c4.tools_used, c4.answer);
    assert_eq!(c4.tools_used, vec!["route_work".to_string()]);
    assert!(c4.answer.contains("desktop"));

    // 22. No model installed: the same session refuses plain chat
    //    with the fix, and still runs the tools.
    let no_model_config = AiConfig {
        model_dir: Some(std::env::temp_dir().join("acm-demo-no-model")),
        ..AiConfig::default()
    };
    let mut bare =
        ChatSession::new(no_model_config, known.clone(), DeviceId("desktop".into())).unwrap();
    println!("\n22. No model installed: chat refused, tools still work");
    println!("    session has a model: {}", bare.has_model());
    let refused = bare
        .chat(ChatRequest::private("Hello", "demo-5"))
        .unwrap_err();
    println!(
        "    refusal names the fix: {}",
        refused
            .to_string()
            .contains("bash scripts/download-model.sh")
    );
    assert!(matches!(refused, acm_ai::ChatError::NoModel(_)));
    let c5 = bare
        .chat(ChatRequest::private(
            "Which device should run the backup?",
            "demo-6",
        ))
        .unwrap();
    println!("    routing tool still answers: {:?}", c5.tools_used);
    assert_eq!(c5.tools_used, vec!["route_work".to_string()]);
    let _ = std::fs::remove_file(&chat_state_path);

    println!("\n=== demo complete ===");
}
