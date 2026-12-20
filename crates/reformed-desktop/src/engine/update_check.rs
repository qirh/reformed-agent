//! `reformed update --json`, run by the engine beside the app for the About page's update check.

use std::io::Read;
use std::process::Stdio;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use super::launch::command;
use super::{span, Config};

/// The most of the engine's answer that is read; the answer is one short line.
const MAX_REPLY: u64 = 4096;

/// What the engine printed, or why it gave no answer: it could not be started, or it did not
/// finish within `deadline`, when it is killed.
pub fn run_update_check(config: &Config, deadline: Duration) -> Result<String, String> {
    let mut child = command(config, &["update", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("the engine could not be started: {err}"))?;
    let started = Instant::now();
    let out = child.stdout.take().expect("standard output was piped");
    let (tx, answer) = channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let read = out.take(MAX_REPLY + 1).read_to_string(&mut text);
        let _ = tx.send(read.map(|_| text));
    });
    let timeout = || format!("the engine did not answer within {}", span(deadline));
    let result = (|| {
        let text = answer
            .recv_timeout(deadline)
            .map_err(|_| timeout())?
            .map_err(|err| format!("the engine reply could not be read: {err}"))?;
        if text.len() as u64 > MAX_REPLY {
            return Err("the engine reply was too long".into());
        }
        loop {
            if let Some(status) = child.try_wait().map_err(|err| err.to_string())? {
                if status.success() {
                    return Ok(text);
                }
                return Err(match crate::updates::parse_reply(&text) {
                    crate::updates::Outcome::Failed(reason) => reason,
                    _ => format!("the engine exited with {status}"),
                });
            }
            if started.elapsed() >= deadline {
                return Err(timeout());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}
