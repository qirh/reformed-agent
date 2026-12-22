//! Native A2A JSON-RPC 2.0 task server and SSRF-guarded outbound client.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use uuid::Uuid;

mod auth;
mod client;
mod http;

pub use auth::{format_bind_addr, is_loopback_host, validate_a2a_bind};
pub use client::{send_a2a_jsonrpc, validate_a2a_endpoint_url, A2aClientOptions};
pub use http::{handle_stream, serve_listener};

/// HTTP route path for native A2A JSON-RPC 2.0 requests.
pub const A2A_PATH: &str = "/a2a";
/// Maximum accepted inbound A2A JSON-RPC request body size (1 MiB).
pub const MAX_A2A_REQUEST_BYTES: usize = 1024 * 1024;
/// Maximum accepted outbound A2A JSON-RPC response body size (1 MiB).
pub const MAX_A2A_RESPONSE_BYTES: usize = 1024 * 1024;
/// Maximum retained in-memory A2A task records.
pub const MAX_A2A_TASKS: usize = 256;

/// Lifecycle state of an A2A task record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum A2aTaskState {
    Submitted,
    Working,
    Completed,
    Canceled,
    Failed,
}

impl A2aTaskState {
    /// Returns `true` when the task cannot transition further.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Canceled | Self::Failed)
    }
}

/// Timestamped state transition entry for an A2A task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct A2aTaskStatus {
    pub state: A2aTaskState,
    pub timestamp: String,
    pub message: String,
}

/// Stored A2A task record returned by `message/send`, `tasks/get` and `tasks/cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct A2aTaskRecord {
    pub id: String,
    pub state: A2aTaskState,
    pub status: A2aTaskStatus,
    pub history: Vec<A2aTaskStatus>,
    pub input: Value,
}

/// Bounded in-memory A2A task store evicting oldest terminal tasks first.
#[derive(Debug)]
pub struct A2aTaskStore {
    max_tasks: usize,
    tasks: HashMap<String, A2aTaskRecord>,
    order: VecDeque<String>,
}

impl Default for A2aTaskStore {
    fn default() -> Self {
        Self::new(MAX_A2A_TASKS)
    }
}

impl A2aTaskStore {
    /// Creates a task store retaining at most `max_tasks` records (minimum 1).
    #[must_use]
    pub fn new(max_tasks: usize) -> Self {
        Self {
            max_tasks: max_tasks.max(1),
            tasks: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Returns the number of stored tasks.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    /// Returns `true` when no tasks are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Looks up a task record by identifier.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<A2aTaskRecord> {
        self.tasks.get(id).cloned()
    }

    /// Inserts a task record, evicting the oldest terminal task first when full.
    pub fn insert(&mut self, record: A2aTaskRecord) -> Result<(), &'static str> {
        if self.tasks.contains_key(&record.id) {
            return Err("task id already exists");
        }
        while self.tasks.len() >= self.max_tasks && !self.order.is_empty() {
            let terminal_index = self.order.iter().position(|id| {
                self.tasks
                    .get(id)
                    .is_some_and(|task| task.state.is_terminal())
            });
            let victim = terminal_index
                .and_then(|index| self.order.remove(index))
                .or_else(|| self.order.pop_front());
            if let Some(evicted_id) = victim {
                self.tasks.remove(&evicted_id);
            }
        }
        self.order.push_back(record.id.clone());
        self.tasks.insert(record.id.clone(), record);
        Ok(())
    }

    fn cancel(&mut self, id: &str, timestamp: &str) -> Result<A2aTaskRecord, (i64, &'static str)> {
        let task = self.tasks.get_mut(id).ok_or((-32001, "task not found"))?;
        if task.state.is_terminal() {
            return Err((-32002, "task is already in terminal state"));
        }
        let canceled = A2aTaskStatus {
            state: A2aTaskState::Canceled,
            timestamp: timestamp.to_string(),
            message: "task canceled".to_string(),
        };
        task.state = A2aTaskState::Canceled;
        task.status = canceled.clone();
        task.history.push(canceled);
        Ok(task.clone())
    }
}

/// Runtime state for the agent-card and A2A JSON-RPC HTTP server.
#[derive(Default)]
pub struct A2aServerState {
    auth_token: Option<String>,
    tasks: Mutex<A2aTaskStore>,
}

impl fmt::Debug for A2aServerState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = self.auth_token.as_ref().map(|_| "[REDACTED]");
        formatter
            .debug_struct("A2aServerState")
            .field("auth_token", &redacted)
            .field("tasks", &self.tasks)
            .finish()
    }
}

impl A2aServerState {
    /// Creates server state with an optional Bearer auth token.
    #[must_use]
    pub fn new(auth_token: Option<String>) -> Self {
        let normalized = auth_token
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        Self {
            auth_token: normalized,
            tasks: Mutex::default(),
        }
    }

    pub(super) fn auth_token(&self) -> Option<&str> {
        self.auth_token.as_deref()
    }
}

fn rpc_err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    })
}

pub(super) fn dispatch_a2a_jsonrpc(body: &[u8], state: &A2aServerState) -> Value {
    let parsed = match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(object)) => object,
        Ok(_) => return rpc_err(Value::Null, -32600, "invalid request"),
        Err(_) => return rpc_err(Value::Null, -32700, "parse error"),
    };
    let id = match parsed.get("id") {
        None | Some(Value::Null) => Value::Null,
        Some(value @ (Value::String(_) | Value::Number(_))) => value.clone(),
        Some(_) => return rpc_err(Value::Null, -32600, "invalid request id"),
    };
    let Some(method) = parsed
        .get("method")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
    else {
        return rpc_err(id, -32600, "missing method");
    };
    if parsed.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return rpc_err(id, -32600, "jsonrpc must be '2.0'");
    }
    let Ok(mut store) = state.tasks.lock() else {
        return rpc_err(id, -32603, "task store unavailable");
    };
    execute_a2a_method(method, id, parsed.get("params"), &mut store)
}

fn execute_a2a_method(
    method: &str,
    id: Value,
    params: Option<&Value>,
    store: &mut A2aTaskStore,
) -> Value {
    let require_task_id = || {
        params
            .and_then(|value| value.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or((-32602, "missing required 'id' parameter"))
    };
    let outcome = match method {
        "message/send" => params
            .and_then(Value::as_object)
            .ok_or((-32602, "params must be an object"))
            .and_then(|object| build_task_record(object).map_err(|reason| (-32602, reason)))
            .and_then(|record| {
                store
                    .insert(record.clone())
                    .map(|()| record)
                    .map_err(|reason| (-32602, reason))
            }),
        "tasks/get" => require_task_id()
            .and_then(|task_id| store.get(task_id).ok_or((-32001, "task not found"))),
        "tasks/cancel" => {
            require_task_id().and_then(|task_id| store.cancel(task_id, &super::now_rfc3339()))
        }
        _ => return rpc_err(id, -32601, format!("unknown method '{method}'")),
    };
    match outcome {
        Ok(record) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": serde_json::to_value(record).unwrap_or_default(),
        }),
        Err((code, message)) => rpc_err(id, code, message),
    }
}

fn parse_optional_task_id(params: &Map<String, Value>) -> Result<String, &'static str> {
    match params.get("id") {
        None | Some(Value::Null) => Ok(format!("task-{}", Uuid::new_v4())),
        Some(Value::String(raw))
            if (1..=128).contains(&raw.trim().len()) && !raw.chars().any(char::is_control) =>
        {
            Ok(raw.trim().to_string())
        }
        Some(_) => Err("invalid task 'id' parameter"),
    }
}

fn build_task_record(params: &Map<String, Value>) -> Result<A2aTaskRecord, &'static str> {
    let message = params.get("message").ok_or("missing 'message' parameter")?;
    let valid_message = matches!(message, Value::String(text) if !text.trim().is_empty())
        || matches!(message, Value::Object(object) if !object.is_empty());
    if !valid_message {
        return Err("'message' must be a non-empty string or object");
    }
    let task_id = parse_optional_task_id(params)?;
    let blocking = params
        .get("configuration")
        .and_then(|config| config.get("blocking"))
        .or_else(|| params.get("blocking"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let timestamp = super::now_rfc3339();
    let step = |state, text: &str| A2aTaskStatus {
        state,
        timestamp: timestamp.clone(),
        message: text.to_string(),
    };
    let mut history = vec![
        step(A2aTaskState::Submitted, "task accepted"),
        step(A2aTaskState::Working, "processing message"),
    ];
    if blocking {
        history.push(step(A2aTaskState::Completed, "task completed"));
    }
    let status = history.last().cloned().ok_or("empty task history")?;
    Ok(A2aTaskRecord {
        id: task_id,
        state: status.state,
        status,
        history,
        input: message.clone(),
    })
}

#[cfg(test)]
#[path = "a2a_tests.rs"]
mod tests;
