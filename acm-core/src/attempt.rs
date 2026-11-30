//! Durable attempt record: remember what was tried, and what finished.
//!
//! The idea is borrowed from chaz (arcuru/chaz, AGPL-3.0) — see
//! `INTEGRATION.md` — where the server records an attempt in its
//! database *before* running an agent task, so a completed request
//! is never run again after a restart. Chaz does this in Eidetica,
//! a decentralised Merkle-CRDT database; this is deliberately
//! much smaller: an in-memory log with an optional JSON file
//! backing, in a path the caller chooses. No Eidetica code was
//! used here — its licence (AGPL-3.0) is incompatible with this
//! repo's Apache-2.0 licence — and no code was copied from chaz.
//!
//! The rule this enforces: record the attempt *first*, mark it
//! complete *after*. A process that restarts loads the log and
//! asks `has_completed` before running anything — a completed
//! task is not re-run, an incomplete one may be retried or
//! resumed from its checkpoint. Without the record, a restart
//! re-runs work that already happened, and the user pays twice
//! for the same answer.
//!
//! This log is standalone: it does not touch routing, and the
//! assistant does not consult it on its own yet. The caller
//! checks `has_completed` before starting a task, calls
//! `record_attempt` before running it, and `mark_complete`
//! after it finishes. Wiring it into the assistant turn is a
//! later step; the routing must not be disturbed to fit it.
//!
//! Safety rule, as with the file store in `acm-ai::persist`:
//! a corrupted or truncated file is an error, never silently
//! accepted as an empty log. Accepting a damaged log as empty
//! would re-run completed work without telling anyone.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::device::DeviceId;

/// Errors from the attempt log.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum AttemptError {
    #[error("cannot read or write the attempt log file: {0}")]
    Io(String),
    #[error("the attempt log file is damaged or truncated: {0}")]
    Corrupt(String),
    #[error("unsupported attempt log version {0}; this code reads version 1 only")]
    UnsupportedVersion(u32),
    #[error("no attempt recorded for task {0}")]
    UnknownTask(String),
}

/// Whether an attempt finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttemptStatus {
    /// Recorded, started, not yet finished. May be retried.
    Pending,
    /// Finished. Must not be run again.
    Complete,
}

/// One recorded attempt: which task, on which device, and
/// whether it finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptRecord {
    pub task_id: String,
    pub device_id: DeviceId,
    pub status: AttemptStatus,
    /// How many times this task has been started.
    pub attempts: u32,
    pub updated_at_secs: u64,
}

/// The on-disk format. Version 1.
#[derive(Debug, Serialize, Deserialize)]
struct PersistedLog {
    version: u32,
    attempts: Vec<AttemptRecord>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The durable attempt record.
#[derive(Debug, Clone, Default)]
pub struct AttemptLog {
    attempts: Vec<AttemptRecord>,
}

impl AttemptLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.attempts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.attempts.is_empty()
    }

    pub fn records(&self) -> &[AttemptRecord] {
        &self.attempts
    }

    /// Record an attempt *before* running the task. If the task
    /// already completed, this does nothing and returns
    /// `Ok(false)` — the caller must not run it again. If it
    /// is pending, the attempt count goes up (a retry) and it
    /// returns `Ok(true)`. A new task is recorded as pending
    /// and returns `Ok(true)`.
    pub fn record_attempt(
        &mut self,
        task_id: &str,
        device_id: &DeviceId,
    ) -> Result<bool, AttemptError> {
        if let Some(rec) = self.attempts.iter_mut().find(|r| r.task_id == task_id) {
            if rec.status == AttemptStatus::Complete {
                return Ok(false);
            }
            rec.attempts += 1;
            rec.device_id = device_id.clone();
            rec.updated_at_secs = now_secs();
            return Ok(true);
        }
        self.attempts.push(AttemptRecord {
            task_id: task_id.to_string(),
            device_id: device_id.clone(),
            status: AttemptStatus::Pending,
            attempts: 1,
            updated_at_secs: now_secs(),
        });
        Ok(true)
    }

    /// Mark a task complete, after it finishes. Errors if no
    /// attempt was ever recorded for it.
    pub fn mark_complete(&mut self, task_id: &str) -> Result<(), AttemptError> {
        let rec = self
            .attempts
            .iter_mut()
            .find(|r| r.task_id == task_id)
            .ok_or_else(|| AttemptError::UnknownTask(task_id.to_string()))?;
        rec.status = AttemptStatus::Complete;
        rec.updated_at_secs = now_secs();
        Ok(())
    }

    /// True only if this task finished. A restarted process
    /// asks this before running anything.
    pub fn has_completed(&self, task_id: &str) -> bool {
        self.attempts
            .iter()
            .any(|r| r.task_id == task_id && r.status == AttemptStatus::Complete)
    }

    /// True if the task was recorded and has not finished.
    pub fn is_pending(&self, task_id: &str) -> bool {
        self.attempts
            .iter()
            .any(|r| r.task_id == task_id && r.status == AttemptStatus::Pending)
    }

    /// How many times the task has been started (0 if never).
    pub fn attempts_used(&self, task_id: &str) -> u32 {
        self.attempts
            .iter()
            .find(|r| r.task_id == task_id)
            .map(|r| r.attempts)
            .unwrap_or(0)
    }

    /// Save the log to a file, as JSON. The caller chooses the
    /// path — one file per Twin/log.
    pub fn save(&self, path: &Path) -> Result<(), AttemptError> {
        let persisted = PersistedLog {
            version: 1,
            attempts: self.attempts.clone(),
        };
        let json = serde_json::to_string_pretty(&persisted)
            .map_err(|e| AttemptError::Corrupt(e.to_string()))?;
        fs::write(path, json).map_err(|e| AttemptError::Io(e.to_string()))?;
        Ok(())
    }

    /// Load a log from a file written by [`AttemptLog::save`].
    /// A missing file is an I/O error; a damaged, truncated or
    /// wrong-version file is an error — never silently treated
    /// as an empty log.
    pub fn load(path: &Path) -> Result<Self, AttemptError> {
        let text = fs::read_to_string(path).map_err(|e| AttemptError::Io(e.to_string()))?;
        if text.trim().is_empty() {
            return Err(AttemptError::Corrupt(
                "attempt log file is empty".to_string(),
            ));
        }
        let persisted: PersistedLog =
            serde_json::from_str(&text).map_err(|e| AttemptError::Corrupt(e.to_string()))?;
        if persisted.version != 1 {
            return Err(AttemptError::UnsupportedVersion(persisted.version));
        }
        Ok(Self {
            attempts: persisted.attempts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("acm-core-attempt-test-{name}.json"))
    }

    fn dev(name: &str) -> DeviceId {
        DeviceId(name.into())
    }

    #[test]
    fn completed_task_is_not_recorded_again() {
        let mut log = AttemptLog::new();
        assert!(log.record_attempt("t1", &dev("desktop")).unwrap());
        log.mark_complete("t1").unwrap();
        assert!(log.has_completed("t1"));
        assert!(!log.is_pending("t1"));
        // A completed task must not be run again.
        assert!(!log.record_attempt("t1", &dev("laptop")).unwrap());
        assert_eq!(log.attempts_used("t1"), 1);
    }

    #[test]
    fn incomplete_attempt_can_be_retried() {
        let mut log = AttemptLog::new();
        assert!(log.record_attempt("t1", &dev("desktop")).unwrap());
        assert!(log.is_pending("t1"));
        assert!(!log.has_completed("t1"));
        // Retry on another device: count goes up, still pending.
        assert!(log.record_attempt("t1", &dev("laptop")).unwrap());
        assert_eq!(log.attempts_used("t1"), 2);
        assert!(log.is_pending("t1"));
    }

    #[test]
    fn mark_complete_of_unknown_task_is_an_error() {
        let mut log = AttemptLog::new();
        let err = log.mark_complete("no-such-task").unwrap_err();
        assert_eq!(err, AttemptError::UnknownTask("no-such-task".to_string()));
    }

    #[test]
    fn completed_task_is_not_rerun_after_restart() {
        let path = temp_path("restart");
        let mut log = AttemptLog::new();
        log.record_attempt("t1", &dev("desktop")).unwrap();
        log.mark_complete("t1").unwrap();
        log.record_attempt("t2", &dev("laptop")).unwrap(); // left pending
        log.save(&path).unwrap();

        // Simulate a restart: drop the log, load it back.
        drop(log);
        let mut loaded = AttemptLog::load(&path).unwrap();
        assert!(loaded.has_completed("t1"));
        assert!(!loaded.record_attempt("t1", &dev("desktop")).unwrap());
        assert!(loaded.is_pending("t2"));
        assert!(loaded.record_attempt("t2", &dev("desktop")).unwrap());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn corrupted_file_is_an_error_not_an_empty_log() {
        let path = temp_path("corrupt");
        fs::write(
            &path,
            "{\"version\": 1, \"attempts\": [{\"task_id\": \"t1\"",
        )
        .unwrap();
        let err = AttemptLog::load(&path).unwrap_err();
        assert!(matches!(err, AttemptError::Corrupt(_)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn wrong_version_is_an_error() {
        let path = temp_path("version");
        fs::write(&path, "{\"version\": 99, \"attempts\": []}").unwrap();
        let err = AttemptLog::load(&path).unwrap_err();
        assert_eq!(err, AttemptError::UnsupportedVersion(99));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn missing_file_is_an_io_error() {
        let path = temp_path("missing-no-such-file");
        let _ = fs::remove_file(&path);
        let err = AttemptLog::load(&path).unwrap_err();
        assert!(matches!(err, AttemptError::Io(_)));
    }
}
