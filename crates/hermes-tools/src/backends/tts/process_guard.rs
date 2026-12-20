//! Timeout and bounded-stderr guards for local TTS subprocesses.

use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::time::timeout;

use hermes_core::{subprocess::CommandNoWindowExt, ToolError};

pub(super) const DEFAULT_SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const MAX_SUBPROCESS_STDERR_BYTES: usize = 64 * 1024;

const KILL_REAP_GRACE: Duration = Duration::from_millis(500);
const PIPE_READ_CHUNK_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy)]
pub(super) struct ProcessLimits {
    pub timeout: Duration,
    pub max_stderr_bytes: usize,
}

impl Default for ProcessLimits {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_SUBPROCESS_TIMEOUT,
            max_stderr_bytes: MAX_SUBPROCESS_STDERR_BYTES,
        }
    }
}

#[derive(Debug)]
pub(super) struct BoundedProcessOutput {
    pub status: ExitStatus,
    pub stderr: Vec<u8>,
    pub stderr_truncated: bool,
}

#[derive(Debug)]
pub(super) enum ProcessRunError {
    Spawn(std::io::Error),
    StdinWrite(std::io::Error),
    Wait(std::io::Error),
    TimedOut(Duration),
}

fn append_bounded_chunk(buf: &mut Vec<u8>, chunk: &[u8], max_bytes: usize, truncated: &mut bool) {
    let remaining = max_bytes.saturating_sub(buf.len());
    if chunk.len() > remaining {
        buf.extend_from_slice(&chunk[..remaining]);
        *truncated = true;
    } else {
        buf.extend_from_slice(chunk);
    }
}

pub(super) async fn read_bounded_stream<R>(reader: Option<R>, max_bytes: usize) -> (Vec<u8>, bool)
where
    R: AsyncRead + Unpin,
{
    let Some(mut stream) = reader else {
        return (Vec::new(), false);
    };
    let mut buf = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; PIPE_READ_CHUNK_BYTES];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => append_bounded_chunk(&mut buf, &chunk[..n], max_bytes, &mut truncated),
        }
    }
    (buf, truncated)
}

pub(super) async fn write_optional_stdin(
    stdin: Option<ChildStdin>,
    payload: Option<&[u8]>,
) -> std::io::Result<()> {
    let Some(bytes) = payload else {
        return Ok(());
    };
    let Some(mut pipe) = stdin else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "child stdin pipe unavailable",
        ));
    };
    pipe.write_all(bytes).await
}

pub(super) fn finalize_process_wait(
    stdin_res: std::io::Result<()>,
    stderr: (Vec<u8>, bool),
    wait_res: std::io::Result<ExitStatus>,
) -> Result<BoundedProcessOutput, ProcessRunError> {
    stdin_res.map_err(ProcessRunError::StdinWrite)?;
    let status = wait_res.map_err(ProcessRunError::Wait)?;
    Ok(BoundedProcessOutput {
        status,
        stderr: stderr.0,
        stderr_truncated: stderr.1,
    })
}

/// Runs `cmd` with its inherited environment. The child gets a stdin pipe only
/// when there is a payload to write; otherwise it gets no stdin, so it never
/// reads the agent's terminal or protocol stream.
pub(super) async fn run_bounded_process(
    mut cmd: Command,
    stdin_payload: Option<&[u8]>,
    limits: ProcessLimits,
) -> Result<BoundedProcessOutput, ProcessRunError> {
    let stdin_mode = if stdin_payload.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    cmd.stdin(stdin_mode)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd.suppress_windows_console();
    let mut child = cmd.spawn().map_err(ProcessRunError::Spawn)?;
    let stdin = child.stdin.take();
    let stderr = child.stderr.take();

    let wait_result = timeout(limits.timeout, async {
        tokio::join!(
            write_optional_stdin(stdin, stdin_payload),
            read_bounded_stream(stderr, limits.max_stderr_bytes),
            child.wait(),
        )
    })
    .await;

    match wait_result {
        Ok((stdin_res, stderr_res, wait_res)) => {
            finalize_process_wait(stdin_res, stderr_res, wait_res)
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = timeout(KILL_REAP_GRACE, child.wait()).await;
            Err(ProcessRunError::TimedOut(limits.timeout))
        }
    }
}

pub(super) fn format_bounded_stderr(bytes: &[u8], truncated: bool) -> String {
    let text = String::from_utf8_lossy(bytes).trim().to_string();
    if !truncated {
        return text;
    }
    if text.is_empty() {
        "[truncated]".to_string()
    } else {
        format!("{text}...[truncated]")
    }
}

pub(super) fn map_piper_error(err: ProcessRunError, binary: &str) -> ToolError {
    match err {
        ProcessRunError::Spawn(e) => {
            ToolError::ExecutionFailed(format!("Failed to start piper binary '{binary}': {e}"))
        }
        ProcessRunError::StdinWrite(e) => {
            ToolError::ExecutionFailed(format!("Failed writing to piper stdin: {e}"))
        }
        ProcessRunError::Wait(e) => {
            ToolError::ExecutionFailed(format!("piper process failed: {e}"))
        }
        ProcessRunError::TimedOut(duration) => ToolError::ExecutionFailed(format!(
            "piper timed out after {:.1}s",
            duration.as_secs_f64()
        )),
    }
}

pub(super) fn map_command_error(err: ProcessRunError, provider_name: &str) -> ToolError {
    match err {
        ProcessRunError::Spawn(e) => ToolError::ExecutionFailed(format!(
            "TTS command provider '{provider_name}' failed to start: {e}"
        )),
        ProcessRunError::StdinWrite(e) | ProcessRunError::Wait(e) => ToolError::ExecutionFailed(
            format!("TTS command provider '{provider_name}' process failed: {e}"),
        ),
        ProcessRunError::TimedOut(duration) => ToolError::ExecutionFailed(format!(
            "TTS command provider '{provider_name}' timed out after {:.1}s",
            duration.as_secs_f64()
        )),
    }
}
