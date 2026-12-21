//! Capture a command's output without leaving its descendants running on cancellation.

use std::io;
use std::process::{ExitStatus, Stdio};

use tokio::process::{Child, ChildStderr, ChildStdout, Command};

use super::process_tree::{self, ProcessTree};

/// Owns the process group on Unix or the job on Windows until the command is reaped.
pub struct PipedChild {
    child: Child,
    tree: ProcessTree,
}

impl PipedChild {
    /// Starts a command with piped output and the caller's stdin policy.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let (child, tree) = process_tree::spawn(command)?;
        Ok(Self { child, tree })
    }

    /// Take both output streams for concurrent reading before calling [`Self::wait`].
    pub fn take_pipes(&mut self) -> (Option<ChildStdout>, Option<ChildStderr>) {
        (self.child.stdout.take(), self.child.stderr.take())
    }

    /// Reap the group leader only once its descendants have closed the output pipes.
    pub async fn wait(mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }
}

impl Drop for PipedChild {
    fn drop(&mut self) {
        // The unreaped leader reserves the group ID. Never signal it after reaping.
        if self.child.id().is_some() {
            let _ = self.tree.kill();
        }
    }
}
