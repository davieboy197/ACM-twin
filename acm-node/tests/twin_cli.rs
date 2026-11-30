//! End-to-end tests for the `twin` CLI: run the real binary as a
//! subprocess, with real JSON files, and check its output and exit
//! code. These are the skill's three tools, exercised the way an
//! agent would actually call them.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use acm_twin::{TwinContext, TwinIdentity, TwinProfile};

fn tmp_file(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("twin-cli-test-{}-{name}", std::process::id()));
    p
}

fn write(path: &PathBuf, text: &str) {
    fs::write(path, text).unwrap();
}

fn run(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_twin"))
        .args(args)
        .output()
        .unwrap();
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

fn devices_json() -> &'static str {
    r#"[
      {"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null},
      {"id": "laptop", "trust": "Paired", "cpu_cores": 8, "ram_gb": 16.0, "has_npu": false, "plugged_in": true, "battery_percent": null},
      {"id": "desktop", "trust": "PairedWithEnclave", "cpu_cores": 16, "ram_gb": 32.0, "has_npu": true, "plugged_in": true, "battery_percent": null}
    ]"#
}

fn private_task_json() -> &'static str {
    r#"{"id": "t1", "sensitivity": "Private", "payload": "summarise my notes"}"#
}

fn checkpoint_json() -> &'static str {
    r#"{"task_id": "t1", "progress_percent": 60, "completed_steps": 6, "total_steps": 10}"#
}

#[test]
fn cli_verify_accepts_a_real_manifest_and_rejects_a_tampered_one() {
    let twin = TwinIdentity::generate();
    let mut context = TwinContext::new();
    context.set("pref.tone", "warm");
    let manifest = twin
        .sign_manifest(TwinProfile::new("Alex"), context, vec![])
        .unwrap();
    let good_path = tmp_file("manifest-good.json");
    write(&good_path, &serde_json::to_string(&manifest).unwrap());
    let (ok, out) = run(&["verify", good_path.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert!(out.contains("manifest: valid"), "{out}");
    assert!(out.contains("recovery: valid"), "{out}");

    let mut tampered = manifest.clone();
    tampered.context.set("pref.tone", "cold");
    let bad_path = tmp_file("manifest-bad.json");
    write(&bad_path, &serde_json::to_string(&tampered).unwrap());
    let (ok, out) = run(&["verify", bad_path.to_str().unwrap()]);
    assert!(!ok, "{out}");
    assert!(out.contains("INVALID"), "{out}");

    let _ = fs::remove_file(good_path);
    let _ = fs::remove_file(bad_path);
}

#[test]
fn cli_route_sends_a_private_task_to_a_paired_device() {
    let task_path = tmp_file("task.json");
    let devices_path = tmp_file("devices.json");
    write(&task_path, private_task_json());
    write(&devices_path, devices_json());
    let (ok, out) = run(&[
        "route",
        task_path.to_str().unwrap(),
        devices_path.to_str().unwrap(),
    ]);
    assert!(ok, "{out}");
    assert!(out.contains("chosen: desktop"), "{out}");
    assert!(!out.contains("stranger"), "{out}");
    let _ = fs::remove_file(task_path);
    let _ = fs::remove_file(devices_path);
}

#[test]
fn cli_route_refuses_a_private_task_with_only_a_stranger() {
    let task_path = tmp_file("task2.json");
    let devices_path = tmp_file("devices2.json");
    write(&task_path, private_task_json());
    write(
        &devices_path,
        r#"[{"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null}]"#,
    );
    let (ok, out) = run(&[
        "route",
        task_path.to_str().unwrap(),
        devices_path.to_str().unwrap(),
    ]);
    assert!(!ok, "{out}");
    assert!(out.contains("refused"), "{out}");
    let _ = fs::remove_file(task_path);
    let _ = fs::remove_file(devices_path);
}

#[test]
fn cli_resume_moves_a_task_off_the_dead_device() {
    let task_path = tmp_file("task3.json");
    let checkpoint_path = tmp_file("checkpoint.json");
    let devices_path = tmp_file("devices3.json");
    write(&task_path, private_task_json());
    write(&checkpoint_path, checkpoint_json());
    write(&devices_path, devices_json());
    let (ok, out) = run(&[
        "resume",
        task_path.to_str().unwrap(),
        checkpoint_path.to_str().unwrap(),
        devices_path.to_str().unwrap(),
        "desktop",
        "1",
    ]);
    assert!(ok, "{out}");
    assert!(out.contains("resumed_on: laptop"), "{out}");
    assert!(out.contains("step 6 of 10"), "{out}");
    let _ = fs::remove_file(task_path);
    let _ = fs::remove_file(checkpoint_path);
    let _ = fs::remove_file(devices_path);
}

#[test]
fn cli_without_args_explains_itself() {
    let (ok, out) = run(&[]);
    assert!(!ok);
    assert!(out.contains("usage:"), "{out}");
}
