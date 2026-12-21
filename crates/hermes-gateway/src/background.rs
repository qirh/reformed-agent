//! Background task management for the gateway.
//!
//! Supports /background and /btw commands that run agent tasks asynchronously.

use hermes_core::sync::MutexExt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Default retention window for finished (`Completed`, `Failed`, `Cancelled`) tasks.
pub const DEFAULT_TASK_RETENTION: jiff::SignedDuration = jiff::SignedDuration::from_hours(1);

/// Status of a background task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    Completed,
    Failed(String),
    Cancelled,
}

/// A background task entry.
#[derive(Debug)]
pub struct BackgroundTask {
    pub id: String,
    pub prompt: String,
    pub status: TaskStatus,
    pub result: Option<String>,
    pub created_at: jiff::Timestamp,
    pub finished_at: Option<jiff::Timestamp>,
}

/// Manages background tasks.
pub struct BackgroundTaskManager {
    tasks: Arc<Mutex<HashMap<String, BackgroundTask>>>,
    max_concurrent: usize,
    retention: jiff::SignedDuration,
}

impl BackgroundTaskManager {
    pub fn new(max_concurrent: usize) -> Self {
        Self::with_retention(max_concurrent, DEFAULT_TASK_RETENTION)
    }

    /// Create a manager with an explicit retention window for finished tasks.
    #[must_use]
    pub fn with_retention(max_concurrent: usize, retention: jiff::SignedDuration) -> Self {
        Self {
            tasks: Arc::new(Mutex::new(HashMap::new())),
            max_concurrent,
            retention,
        }
    }

    fn retain_active_and_fresh(
        tasks: &mut HashMap<String, BackgroundTask>,
        max_age: jiff::SignedDuration,
    ) {
        // An age beyond the earliest instant keeps every task.
        let cutoff = jiff::Timestamp::now()
            .checked_sub(max_age)
            .unwrap_or(jiff::Timestamp::MIN);
        tasks.retain(|_, t| {
            t.status == TaskStatus::Running || t.finished_at.unwrap_or(t.created_at) > cutoff
        });
    }

    /// Submit a new background task.
    pub fn submit(&self, prompt: String) -> Result<String, String> {
        self.submit_with_id(Uuid::new_v4().to_string(), prompt)
    }

    /// Submit a background task with a caller-chosen id (e.g. `bg_…` / `btw_…`).
    pub fn submit_with_id(&self, id: String, prompt: String) -> Result<String, String> {
        let mut tasks = self.tasks.lock_or_recover();
        Self::retain_active_and_fresh(&mut tasks, self.retention);
        let running_count = tasks
            .values()
            .filter(|t| t.status == TaskStatus::Running)
            .count();
        if running_count >= self.max_concurrent {
            return Err(format!(
                "Maximum concurrent background tasks ({}) reached. Wait for a task to complete.",
                self.max_concurrent
            ));
        }
        if tasks.contains_key(&id) {
            return Err("Task id already exists".to_string());
        }

        let task = BackgroundTask {
            id: id.clone(),
            prompt,
            status: TaskStatus::Running,
            result: None,
            created_at: jiff::Timestamp::now(),
            finished_at: None,
        };
        tasks.insert(id.clone(), task);
        Ok(id)
    }

    /// Mark a task as completed with a result.
    pub fn complete(&self, id: &str, result: String) {
        if let Some(task) = self.tasks.lock_or_recover().get_mut(id) {
            task.status = TaskStatus::Completed;
            task.result = Some(result);
            task.finished_at = Some(jiff::Timestamp::now());
        }
    }

    /// Mark a task as failed.
    pub fn fail(&self, id: &str, error: String) {
        if let Some(task) = self.tasks.lock_or_recover().get_mut(id) {
            task.status = TaskStatus::Failed(error);
            task.finished_at = Some(jiff::Timestamp::now());
        }
    }

    /// Cancel a running task.
    pub fn cancel(&self, id: &str) -> bool {
        let mut tasks = self.tasks.lock_or_recover();
        if let Some(task) = tasks.get_mut(id) {
            if task.status == TaskStatus::Running {
                task.status = TaskStatus::Cancelled;
                task.finished_at = Some(jiff::Timestamp::now());
                return true;
            }
        }
        false
    }

    /// Get the status of a task.
    pub fn get_status(&self, id: &str) -> Option<TaskStatus> {
        self.tasks
            .lock_or_recover()
            .get(id)
            .map(|t| t.status.clone())
    }

    /// List all active and fresh finished tasks.
    pub fn list_tasks(&self) -> Vec<(String, TaskStatus, String)> {
        let mut tasks = self.tasks.lock_or_recover();
        Self::retain_active_and_fresh(&mut tasks, self.retention);
        tasks
            .values()
            .map(|t| (t.id.clone(), t.status.clone(), t.prompt.clone()))
            .collect()
    }

    /// Get a task's result.
    pub fn get_result(&self, id: &str) -> Option<String> {
        self.tasks
            .lock_or_recover()
            .get(id)
            .and_then(|t| t.result.clone())
    }

    /// Clean up completed/failed/cancelled tasks finished longer ago than `max_age`.
    pub fn cleanup(&self, max_age: jiff::SignedDuration) {
        let mut tasks = self.tasks.lock_or_recover();
        Self::retain_active_and_fresh(&mut tasks, max_age);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_submit_and_complete() {
        let mgr = BackgroundTaskManager::new(5);
        let id = mgr.submit("test task".to_string()).unwrap();
        assert_eq!(mgr.get_status(&id), Some(TaskStatus::Running));
        mgr.complete(&id, "done".to_string());
        assert_eq!(mgr.get_status(&id), Some(TaskStatus::Completed));
        assert_eq!(mgr.get_result(&id), Some("done".to_string()));
    }

    #[test]
    fn test_max_concurrent() {
        let mgr = BackgroundTaskManager::new(1);
        let _id1 = mgr.submit("task 1".to_string()).unwrap();
        let result = mgr.submit("task 2".to_string());
        assert!(result.is_err());
    }

    #[test]
    fn test_cancel() {
        let mgr = BackgroundTaskManager::new(5);
        let id = mgr.submit("task".to_string()).unwrap();
        assert!(mgr.cancel(&id));
        assert_eq!(mgr.get_status(&id), Some(TaskStatus::Cancelled));
    }

    #[test]
    fn test_list_tasks() {
        let mgr = BackgroundTaskManager::new(5);
        mgr.submit("task 1".to_string()).unwrap();
        mgr.submit("task 2".to_string()).unwrap();
        assert_eq!(mgr.list_tasks().len(), 2);
    }

    #[test]
    fn test_submit_with_id_duplicate_and_cleanup() {
        let mgr = BackgroundTaskManager::new(3);
        let id = mgr
            .submit_with_id("bg_1".to_string(), "p1".to_string())
            .unwrap();
        assert_eq!(
            mgr.submit_with_id("bg_1".to_string(), "dup".to_string()),
            Err("Task id already exists".to_string())
        );
        let running = mgr
            .submit_with_id("bg_2".to_string(), "p2".to_string())
            .unwrap();
        mgr.complete(&id, "ok".to_string());
        mgr.cleanup(jiff::SignedDuration::from_secs(-60));
        assert_eq!(mgr.get_status(&id), None);
        assert_eq!(mgr.get_status(&running), Some(TaskStatus::Running));
    }

    #[test]
    fn auto_retention_evicts_finished_tasks_on_submit_and_list_whilst_keeping_running() {
        let mgr = BackgroundTaskManager::with_retention(3, jiff::SignedDuration::from_secs(-1));
        mgr.submit_with_id("done".into(), "p1".into()).unwrap();
        mgr.submit_with_id("failed".into(), "p2".into()).unwrap();
        mgr.submit_with_id("cancelled".into(), "p3".into()).unwrap();
        mgr.complete("done", "ok".into());
        mgr.fail("failed", "boom".into());
        assert!(mgr.cancel("cancelled"));
        // Cancelling an already-completed task returns false without overwriting status.
        assert!(!mgr.cancel("done"));
        assert_eq!(mgr.get_status("done"), Some(TaskStatus::Completed));

        // Submitting reuses an evicted id atomically and clears expired finished tasks.
        mgr.submit_with_id("done".into(), "reused".into()).unwrap();
        assert_eq!(mgr.get_status("done"), Some(TaskStatus::Running));
        assert_eq!(mgr.get_status("failed"), None);
        assert_eq!(mgr.get_status("cancelled"), None);

        // Listing also prunes finished tasks whilst preserving running ones.
        mgr.submit_with_id("temp".into(), "p4".into()).unwrap();
        mgr.complete("temp", "finished".into());
        let listed = mgr.list_tasks();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, "done");
        assert_eq!(listed[0].1, TaskStatus::Running);
    }

    #[test]
    fn cleanup_measures_age_from_finished_at_and_handles_max_duration() {
        let mgr = BackgroundTaskManager::new(3);
        let id = mgr
            .submit_with_id("long_runner".into(), "p1".into())
            .unwrap();
        // Backdate created_at by 2 hours before completing now.
        let two_hours_ago = jiff::Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_hours(2))
            .expect("timestamp");
        mgr.tasks
            .lock_or_recover()
            .get_mut(&id)
            .expect("task")
            .created_at = two_hours_ago;
        mgr.complete(&id, "fresh finish".into());

        // Freshly finished task must survive DEFAULT_TASK_RETENTION despite old created_at.
        mgr.cleanup(DEFAULT_TASK_RETENTION);
        assert_eq!(mgr.get_status(&id), Some(TaskStatus::Completed));

        // SignedDuration::MAX underflows checked_sub and keeps every task.
        mgr.cleanup(jiff::SignedDuration::MAX);
        assert_eq!(mgr.get_status(&id), Some(TaskStatus::Completed));

        // Backdating finished_at past retention evicts the task.
        mgr.tasks
            .lock_or_recover()
            .get_mut(&id)
            .expect("task")
            .finished_at = Some(two_hours_ago);
        mgr.cleanup(DEFAULT_TASK_RETENTION);
        assert_eq!(mgr.get_status(&id), None);
    }
}
