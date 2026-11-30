use acm_core::device::DeviceId;
use acm_core::self_resolve::TaskCheckpoint;
use acm_core::task::{route_task, KnownDevice, Sensitivity, Task, TaskError};
use thiserror::Error;

use crate::backend::{AiBackend, AiError};

#[derive(Debug, Error)]
pub enum AiTaskError {
    #[error("routing failed: {0}")]
    Routing(#[from] TaskError),
    #[error("AI backend failed: {0}")]
    Backend(#[from] AiError),
}

/// What kind of AI work this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiKind {
    /// Generate text from a prompt.
    Generate,
    /// Summarise the prompt (local backend) or the text.
    Summarise,
    /// Embed the prompt into a vector.
    Embed,
}

/// An AI task, routed by the Twin's rules before any prompt is sent.
///
/// Sensitivity is the whole point: a `Private` AI task is only
/// ever run on a paired device, even if an untrusted device has
/// the bigger model. A private prompt must never be sent to a
/// stranger's node to get a faster answer.
#[derive(Debug, Clone)]
pub struct AiTask {
    pub id: String,
    pub prompt: String,
    pub sensitivity: Sensitivity,
    pub kind: AiKind,
    pub model: Option<String>,
}

/// The result of running an AI task, with its checkpoint so a
/// woken device can continue it instead of starting over.
#[derive(Debug, Clone)]
pub struct AiResult {
    pub device: DeviceId,
    pub output: String,
    pub embedding: Option<Vec<f32>>,
    pub checkpoint: TaskCheckpoint,
}

/// Route an AI task to the best eligible device, then run it there.
///
/// The backend is called by the *caller* on the chosen device in a
/// real deployment — this function runs it in-process so the rule
/// can be tested end to end: route first, check trust, then generate.
/// The prompt is never handed to the backend before routing succeeds.
pub fn run_ai_task(
    task: &AiTask,
    devices: &[KnownDevice],
    backend: &dyn AiBackend,
) -> Result<AiResult, AiTaskError> {
    let core_task = Task {
        id: task.id.clone(),
        sensitivity: task.sensitivity,
        payload: task.prompt.clone(),
    };
    let device = route_task(&core_task, devices)?;
    let mut checkpoint = TaskCheckpoint::new(&task.id, 2);
    checkpoint.advance(1);

    let (output, embedding) = match task.kind {
        AiKind::Generate | AiKind::Summarise => (backend.generate(&task.prompt)?, None),
        AiKind::Embed => {
            let vec = backend.embed(&task.prompt)?;
            (format!("embedded {} dimensions", vec.len()), Some(vec))
        }
    };
    checkpoint.advance(1);

    Ok(AiResult {
        device: device.id.clone(),
        output,
        embedding,
        checkpoint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::LocalBackend;
    use acm_core::device::{Capability, TrustLevel};

    fn dev(name: &str, cores: u32, trust: TrustLevel) -> KnownDevice {
        KnownDevice {
            id: DeviceId(name.into()),
            trust,
            capability: Capability {
                device_name: name.into(),
                cpu_cores: cores,
                ram_gb: 16.0,
                has_npu: false,
                battery_percent: None,
                plugged_in: true,
            },
        }
    }

    fn ai_task(sens: Sensitivity) -> AiTask {
        AiTask {
            id: "ai-1".into(),
            prompt: "Summarise this. Second sentence.".into(),
            sensitivity: sens,
            kind: AiKind::Summarise,
            model: None,
        }
    }

    #[test]
    fn private_ai_task_never_goes_to_untrusted() {
        let devices = vec![
            dev("stranger", 64, TrustLevel::Untrusted),
            dev("my-laptop", 8, TrustLevel::Paired),
        ];
        let result = run_ai_task(&ai_task(Sensitivity::Private), &devices, &LocalBackend).unwrap();
        assert_eq!(result.device.0, "my-laptop");
        assert!(result.output.contains("Summarise this"));
    }

    #[test]
    fn private_ai_task_with_only_untrusted_is_an_error() {
        let devices = vec![dev("stranger", 64, TrustLevel::Untrusted)];
        let err = run_ai_task(&ai_task(Sensitivity::Private), &devices, &LocalBackend).unwrap_err();
        assert!(matches!(
            err,
            AiTaskError::Routing(TaskError::NoEligibleDevice)
        ));
    }

    #[test]
    fn public_ai_task_can_use_the_fastest_device() {
        let devices = vec![
            dev("stranger", 64, TrustLevel::Untrusted),
            dev("my-laptop", 8, TrustLevel::Paired),
        ];
        let result = run_ai_task(&ai_task(Sensitivity::Public), &devices, &LocalBackend).unwrap();
        assert_eq!(result.device.0, "stranger");
    }

    #[test]
    fn ai_embed_task_returns_a_vector_and_a_complete_checkpoint() {
        let devices = vec![dev("my-laptop", 8, TrustLevel::Paired)];
        let mut task = ai_task(Sensitivity::Private);
        task.kind = AiKind::Embed;
        let result = run_ai_task(&task, &devices, &LocalBackend).unwrap();
        assert_eq!(result.embedding.unwrap().len(), 8);
        assert!(result.checkpoint.is_complete());
    }
}
