//! Short startup probes only. The supervisor owns the pipe, even if a
//! descendant outlives the command. Dropping the read cancels it in place.

use std::io;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;
use std::time::Instant;

use tokio::io::AsyncRead;
use tokio::io::AsyncReadExt;

use super::Event;

pub(super) enum Reply {
    Output(Vec<u8>),
    Refused,
    Timeout,
    Stop,
}

#[cfg(unix)]
async fn pipe() -> io::Result<(impl AsyncRead + Unpin, Stdio)> {
    let (writer, reader) = tokio::net::unix::pipe::pipe()?;
    Ok((reader, writer.into_blocking_fd()?.into()))
}

#[cfg(windows)]
async fn pipe() -> io::Result<(impl AsyncRead + Unpin, Stdio)> {
    // Ordinary Windows child stdout uses blocking reads. Only the supervisor's
    // end needs overlapped I/O. Connect both ends before spawning the child.
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(io::Error::other)?;
    let name = format!(
        r"\\.\pipe\reformed-probe-{:032x}",
        u128::from_ne_bytes(nonce)
    );
    let reader = tokio::net::windows::named_pipe::ServerOptions::new()
        .first_pipe_instance(true)
        .max_instances(1)
        .reject_remote_clients(true)
        .access_outbound(false)
        .create(&name)?;
    let writer = std::fs::File::options().write(true).open(name)?;
    reader.connect().await?;
    Ok((reader, writer.into()))
}

fn stopping(inbox: &Receiver<Event>) -> bool {
    matches!(
        inbox.try_recv(),
        Ok(Event::Stop) | Err(TryRecvError::Disconnected)
    )
}

pub(super) fn run(
    mut command: Command,
    inbox: &Receiver<Event>,
    limit: u64,
    deadline: Duration,
) -> io::Result<Reply> {
    if stopping(inbox) {
        return Ok(Reply::Stop);
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let (reader, writer) = pipe().await?;
            let mut child = command
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .stdout(writer)
                .spawn()?;
            drop(command);
            let result = collect(&mut child, reader, inbox, limit, deadline).await;
            let _ = child.kill();
            let _ = child.wait();
            result
        })
}

async fn collect(
    child: &mut Child,
    reader: impl AsyncRead + Unpin,
    inbox: &Receiver<Event>,
    limit: u64,
    mut deadline: Duration,
) -> io::Result<Reply> {
    let start = Instant::now();
    let mut output = Vec::new();
    let mut reader = reader.take(limit + 1);
    let mut eof = false;
    loop {
        if stopping(inbox) {
            return Ok(Reply::Stop);
        }
        let remaining = deadline.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(Reply::Timeout);
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Ok(Reply::Refused);
            }
            if eof {
                return Ok(Reply::Output(output));
            }
            deadline = deadline.min(start.elapsed() + Duration::from_millis(500));
        }
        tokio::select! {
            result = reader.read_buf(&mut output), if !eof => {
                eof = result? == 0;
                if output.len() as u64 > limit {
                    return Ok(Reply::Refused);
                }
            }
            () = tokio::time::sleep(remaining.min(Duration::from_millis(20))) => {}
        }
    }
}
