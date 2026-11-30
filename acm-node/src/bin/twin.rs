//! `twin` — a small command-line wrapper around the ACM-twin crates.
//!
//! This is the tool the Twin Skill (`skills/twin/SKILL.md`) tells an
//! agent to call. Three tools, nothing else:
//!
//! - `twin verify <manifest.json>` — is this Twin manifest signed by
//!   the Twin it claims to be? A tampered manifest is rejected.
//! - `twin route <task.json> <devices.json>` — where may this task
//!   go? A private task only ever goes to a paired device.
//! - `twin resume <task.json> <checkpoint.json> <devices.json>
//!   <failed-device-id> [attempts-used]` — a device died mid-task:
//!   where does the task go now? The failed device is excluded,
//!   and after 3 attempts the mesh gives up instead of retrying
//!   forever.
//! - `twin wake-up <task.json> <checkpoint.json> <woken.json>
//!   <devices.json> [resumed-elsewhere-device-id]` — a device
//!   woke up and called back in: does it continue the held task
//!   from its checkpoint, or does the task stay where it resumed?
//!
//! Input files are plain JSON. `task.json` is a `Task`:
//! `{"id": "t1", "sensitivity": "Private", "payload": "..."}`.
//! `devices.json` is a list of devices:
//! `{"id": "laptop", "trust": "Paired", "cpu_cores": 8,
//!   "ram_gb": 16.0, "has_npu": false, "plugged_in": true,
//!   "battery_percent": null}` — `trust` is one of `Paired`,
//! `PairedWithEnclave`, `Untrusted`. `checkpoint.json` is a
//! `TaskCheckpoint`: `{"task_id": "t1", "progress_percent": 60,
//! "completed_steps": 6, "total_steps": 10}`. `manifest.json`
//! is a serialised `TwinManifest`.
//!
//! Exit code 0 means the tool ran and the answer is yes / a device
//! was chosen / the task was resumed. Exit code 1 means refused,
//! invalid, or unusable input — and the reason is printed.
//! A refusal is an answer, not a crash: a private task with no
//! eligible device exits 1 with "refused: no eligible device".

use std::fs;
use std::process::ExitCode;

use acm_core::{
    on_wake_up, resolve_task_failure, route_task, Capability, DeviceId, KnownDevice, Resolution,
    Task, TaskCheckpoint, TrustLevel, WakeUpDecision,
};
use acm_twin::TwinManifest;
use serde::Deserialize;

/// One device, as written in `devices.json`.
#[derive(Debug, Deserialize)]
struct DeviceInput {
    id: String,
    trust: TrustLevel,
    cpu_cores: u32,
    ram_gb: f64,
    has_npu: bool,
    plugged_in: bool,
    battery_percent: Option<u8>,
}

impl DeviceInput {
    fn to_known(&self) -> KnownDevice {
        KnownDevice {
            id: DeviceId(self.id.clone()),
            trust: self.trust,
            capability: Capability {
                device_name: self.id.clone(),
                cpu_cores: self.cpu_cores,
                ram_gb: self.ram_gb,
                has_npu: self.has_npu,
                battery_percent: self.battery_percent,
                plugged_in: self.plugged_in,
            },
        }
    }
}

/// A checkpoint, as written in `checkpoint.json`.
#[derive(Debug, Deserialize)]
struct CheckpointInput {
    task_id: String,
    progress_percent: u8,
    completed_steps: u32,
    total_steps: u32,
}

impl CheckpointInput {
    fn to_checkpoint(&self) -> TaskCheckpoint {
        TaskCheckpoint {
            task_id: self.task_id.clone(),
            progress_percent: self.progress_percent,
            completed_steps: self.completed_steps,
            total_steps: self.total_steps,
        }
    }
}

/// Verify a manifest file. Returns true only if the main signature
/// and the recovery signature both check out.
fn verify_manifest_json(text: &str) -> Result<(bool, bool), String> {
    let manifest: TwinManifest =
        serde_json::from_str(text).map_err(|e| format!("cannot parse manifest: {e}"))?;
    Ok((
        manifest.verify().is_ok(),
        manifest.verify_recovery().is_ok(),
    ))
}

/// Route a task given JSON text. Returns the chosen device id,
/// or an error string when no device is eligible.
fn route_from_json(task_json: &str, devices_json: &str) -> Result<String, String> {
    let task: Task =
        serde_json::from_str(task_json).map_err(|e| format!("cannot parse task: {e}"))?;
    let inputs: Vec<DeviceInput> =
        serde_json::from_str(devices_json).map_err(|e| format!("cannot parse devices: {e}"))?;
    let devices: Vec<KnownDevice> = inputs.iter().map(DeviceInput::to_known).collect();
    let chosen = route_task(&task, &devices).map_err(|e| format!("refused: {e}"))?;
    Ok(chosen.id.0.clone())
}

/// Resume a task after a device failed, given JSON text.
/// Returns a plain-English description of the resolution.
fn resume_from_json(
    task_json: &str,
    checkpoint_json: &str,
    devices_json: &str,
    failed_device: &str,
    attempts_used: u32,
) -> Result<String, String> {
    let task: Task =
        serde_json::from_str(task_json).map_err(|e| format!("cannot parse task: {e}"))?;
    let checkpoint_in: CheckpointInput = serde_json::from_str(checkpoint_json)
        .map_err(|e| format!("cannot parse checkpoint: {e}"))?;
    let checkpoint = checkpoint_in.to_checkpoint();
    let inputs: Vec<DeviceInput> =
        serde_json::from_str(devices_json).map_err(|e| format!("cannot parse devices: {e}"))?;
    let devices: Vec<KnownDevice> = inputs.iter().map(DeviceInput::to_known).collect();
    let resolution = resolve_task_failure(
        &task,
        &DeviceId(failed_device.to_string()),
        &devices,
        attempts_used,
    )
    .map_err(|e| format!("cannot resolve: {e}"))?;
    // The checkpoint travels with the task: a resumed task continues
    // from where it got to, it does not restart.
    Ok(match resolution {
        Resolution::ResumedOn(id) => format!(
            "resumed_on: {} (from step {} of {})",
            id.0, checkpoint.completed_steps, checkpoint.total_steps
        ),
        Resolution::EscalatedToUser { reason } => format!("escalated: {reason}"),
        Resolution::GaveUpAfterRetries { attempts } => {
            format!("gave_up_after: {attempts} attempts")
        }
    })
}

/// What happens when a device wakes up and calls back in.
fn wake_up_decision_json(
    task_json: &str,
    checkpoint_json: &str,
    woken_json: &str,
    resumed_elsewhere: Option<&str>,
    devices_json: &str,
) -> Result<String, String> {
    let task: Task =
        serde_json::from_str(task_json).map_err(|e| format!("cannot parse task: {e}"))?;
    let checkpoint_in: CheckpointInput = serde_json::from_str(checkpoint_json)
        .map_err(|e| format!("cannot parse checkpoint: {e}"))?;
    let checkpoint = checkpoint_in.to_checkpoint();
    let woken_in: DeviceInput =
        serde_json::from_str(woken_json).map_err(|e| format!("cannot parse woken device: {e}"))?;
    let woken = woken_in.to_known();
    let inputs: Vec<DeviceInput> =
        serde_json::from_str(devices_json).map_err(|e| format!("cannot parse devices: {e}"))?;
    let devices: Vec<KnownDevice> = inputs.iter().map(DeviceInput::to_known).collect();
    let resumed = resumed_elsewhere.map(|id| DeviceId(id.to_string()));
    Ok(
        match on_wake_up(&task, &checkpoint, &woken, resumed.as_ref(), &devices) {
            WakeUpDecision::ContinueOnWokenDevice { device, checkpoint } => format!(
                "continue_on: {} (from step {} of {})",
                device.0, checkpoint.completed_steps, checkpoint.total_steps
            ),
            WakeUpDecision::KeepOnCurrentDevice { device } => {
                format!("keep_on: {}", device.0)
            }
            WakeUpDecision::AlreadyComplete => "already_complete".to_string(),
            WakeUpDecision::NotEligible { reason } => format!("not_eligible: {reason}"),
        },
    )
}

fn usage() -> &'static str {
    "usage:\n  twin verify <manifest.json>\n  twin route <task.json> <devices.json>\n  twin resume <task.json> <checkpoint.json> <devices.json> <failed-device-id> [attempts-used]\n  twin wake-up <task.json> <checkpoint.json> <woken.json> <devices.json> [resumed-elsewhere-device-id]"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        eprintln!("{}", usage());
        return ExitCode::from(1);
    };
    match cmd.as_str() {
        "verify" => {
            let Some(path) = args.get(1) else {
                eprintln!("{}", usage());
                return ExitCode::from(1);
            };
            let text = match fs::read_to_string(path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("cannot read {path}: {e}");
                    return ExitCode::from(1);
                }
            };
            match verify_manifest_json(&text) {
                Ok((true, true)) => {
                    println!("manifest: valid");
                    println!("recovery: valid");
                    ExitCode::SUCCESS
                }
                Ok((main, recovery)) => {
                    println!("manifest: {}", if main { "valid" } else { "INVALID" });
                    println!("recovery: {}", if recovery { "valid" } else { "INVALID" });
                    ExitCode::from(1)
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        "route" => {
            let (Some(task_path), Some(devices_path)) = (args.get(1), args.get(2)) else {
                eprintln!("{}", usage());
                return ExitCode::from(1);
            };
            let task_json = match fs::read_to_string(task_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("cannot read {task_path}: {e}");
                    return ExitCode::from(1);
                }
            };
            let devices_json = match fs::read_to_string(devices_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("cannot read {devices_path}: {e}");
                    return ExitCode::from(1);
                }
            };
            match route_from_json(&task_json, &devices_json) {
                Ok(id) => {
                    println!("chosen: {id}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        "resume" => {
            let (Some(task_path), Some(checkpoint_path), Some(devices_path), Some(failed)) =
                (args.get(1), args.get(2), args.get(3), args.get(4))
            else {
                eprintln!("{}", usage());
                return ExitCode::from(1);
            };
            let attempts: u32 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(1);
            let read = |p: &str| fs::read_to_string(p).map_err(|e| format!("cannot read {p}: {e}"));
            let task_json = match read(task_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let checkpoint_json = match read(checkpoint_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let devices_json = match read(devices_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            match resume_from_json(
                &task_json,
                &checkpoint_json,
                &devices_json,
                failed,
                attempts,
            ) {
                Ok(line) => {
                    println!("{line}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        "wake-up" => {
            let (Some(task_path), Some(checkpoint_path), Some(woken_path), Some(devices_path)) =
                (args.get(1), args.get(2), args.get(3), args.get(4))
            else {
                eprintln!("{}", usage());
                return ExitCode::from(1);
            };
            let resumed = args.get(5).map(String::as_str);
            let read = |p: &str| fs::read_to_string(p).map_err(|e| format!("cannot read {p}: {e}"));
            let task_json = match read(task_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let checkpoint_json = match read(checkpoint_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let woken_json = match read(woken_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let devices_json = match read(devices_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            match wake_up_decision_json(
                &task_json,
                &checkpoint_json,
                &woken_json,
                resumed,
                &devices_json,
            ) {
                Ok(line) => {
                    println!("{line}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        _ => {
            eprintln!("unknown command: {cmd}\n{}", usage());
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_twin::{TwinContext, TwinIdentity, TwinProfile};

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

    fn real_manifest_json(tamper: bool) -> String {
        let twin = TwinIdentity::generate();
        let mut context = TwinContext::new();
        context.set("pref.tone", "warm");
        let manifest = twin
            .sign_manifest(TwinProfile::new("Alex"), context, vec![])
            .unwrap();
        let mut manifest = manifest;
        if tamper {
            manifest.context.set("pref.tone", "cold");
        }
        serde_json::to_string(&manifest).unwrap()
    }

    #[test]
    fn verify_accepts_a_real_manifest() {
        let (main, recovery) = verify_manifest_json(&real_manifest_json(false)).unwrap();
        assert!(main);
        assert!(recovery);
    }

    #[test]
    fn verify_rejects_a_tampered_manifest() {
        let (main, _) = verify_manifest_json(&real_manifest_json(true)).unwrap();
        assert!(!main);
    }

    #[test]
    fn verify_rejects_garbage() {
        assert!(verify_manifest_json("not json").is_err());
    }

    #[test]
    fn route_private_task_goes_to_a_paired_device_not_stranger() {
        let chosen = route_from_json(private_task_json(), devices_json()).unwrap();
        assert_eq!(chosen, "desktop");
    }

    #[test]
    fn route_private_task_with_only_stranger_is_refused() {
        let only_stranger = r#"[
          {"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null}
        ]"#;
        let err = route_from_json(private_task_json(), only_stranger).unwrap_err();
        assert!(err.contains("refused"));
    }

    #[test]
    fn route_public_task_may_use_the_stranger() {
        let public = r#"{"id": "t1", "sensitivity": "Public", "payload": "hello"}"#;
        let chosen = route_from_json(public, devices_json()).unwrap();
        assert_eq!(chosen, "stranger");
    }

    #[test]
    fn route_rejects_an_unknown_trust_level() {
        let bad = r#"[
          {"id": "x", "trust": "BestFriend", "cpu_cores": 8, "ram_gb": 16.0, "has_npu": false, "plugged_in": true, "battery_percent": null}
        ]"#;
        assert!(route_from_json(private_task_json(), bad).is_err());
    }

    #[test]
    fn resume_excludes_the_failed_device() {
        // The laptop died mid-task. The 64-core stranger must not
        // get it, and the dead laptop must not get it again.
        let line = resume_from_json(
            private_task_json(),
            checkpoint_json(),
            devices_json(),
            "desktop",
            1,
        )
        .unwrap();
        assert!(line.starts_with("resumed_on: laptop"), "{line}");
        assert!(line.contains("step 6 of 10"), "{line}");
    }

    #[test]
    fn resume_escalates_when_no_paired_device_is_left() {
        let only_stranger_and_dead = r#"[
          {"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null},
          {"id": "laptop", "trust": "Paired", "cpu_cores": 8, "ram_gb": 16.0, "has_npu": false, "plugged_in": true, "battery_percent": null}
        ]"#;
        let line = resume_from_json(
            private_task_json(),
            checkpoint_json(),
            only_stranger_and_dead,
            "laptop",
            1,
        )
        .unwrap();
        assert!(line.starts_with("escalated:"), "{line}");
    }

    #[test]
    fn resume_gives_up_after_max_attempts() {
        let line = resume_from_json(
            private_task_json(),
            checkpoint_json(),
            devices_json(),
            "desktop",
            3,
        )
        .unwrap();
        assert!(line.starts_with("gave_up_after: 3"), "{line}");
    }

    #[test]
    fn wake_up_continues_from_checkpoint_not_from_start() {
        let woken = r#"{"id": "desktop", "trust": "PairedWithEnclave", "cpu_cores": 16, "ram_gb": 32.0, "has_npu": true, "plugged_in": true, "battery_percent": null}"#;
        let line = wake_up_decision_json(
            private_task_json(),
            checkpoint_json(),
            woken,
            None,
            devices_json(),
        )
        .unwrap();
        assert_eq!(line, "continue_on: desktop (from step 6 of 10)");
    }

    #[test]
    fn wake_up_does_not_steal_a_task_already_resumed_elsewhere() {
        let woken = r#"{"id": "desktop", "trust": "PairedWithEnclave", "cpu_cores": 16, "ram_gb": 32.0, "has_npu": true, "plugged_in": true, "battery_percent": null}"#;
        let line = wake_up_decision_json(
            private_task_json(),
            checkpoint_json(),
            woken,
            Some("laptop"),
            devices_json(),
        )
        .unwrap();
        assert_eq!(line, "keep_on: laptop");
    }

    #[test]
    fn wake_up_by_an_untrusted_device_is_not_eligible() {
        let woken = r#"{"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null}"#;
        let line = wake_up_decision_json(
            private_task_json(),
            checkpoint_json(),
            woken,
            None,
            devices_json(),
        )
        .unwrap();
        assert!(line.starts_with("not_eligible:"), "{line}");
    }

    #[test]
    fn trust_mapping_never_treats_untrusted_as_paired() {
        // The CLI maps JSON trust levels straight onto the real
        // TrustLevel enum, so this test guards the mapping itself:
        // if the mapping ever treated "Untrusted" as paired, the
        // private route would pick the 64-core stranger.
        let chosen = route_from_json(private_task_json(), devices_json()).unwrap();
        assert_ne!(chosen, "stranger");
    }
}
