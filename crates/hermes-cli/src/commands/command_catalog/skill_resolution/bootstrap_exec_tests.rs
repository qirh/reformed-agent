use super::*;

#[tokio::test]
async fn timing_out_after_the_shell_exits_stops_its_background_writer() {
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("join")
        .expect("tempdir");
    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.current_dir(dir.path())
        .env_clear()
        .arg("-c")
        .arg("(/bin/sleep 1; echo late > marker) & echo ready > started");
    let capture = run_bounded_command(&mut cmd, 128, StreamCaptureMode::Head);
    assert!(tokio::time::timeout(Duration::from_millis(500), capture)
        .await
        .is_err());
    assert!(tokio::fs::try_exists(dir.path().join("started")).await.expect("startup marker"));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!tokio::fs::try_exists(dir.path().join("marker")).await.expect("late marker"));
}

/// A backslash still marks the executable as a path inside the skill
/// directory, and a 4 KiB failure output, far under the cap, is kept whole.
#[tokio::test]
async fn bootstrap_exec_runs_backslash_paths_in_the_skill_dir_and_keeps_4_kib_output() {
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("join")
        .expect("tempdir");
    std::os::unix::fs::symlink("/bin/sh", dir.path().join("sh\\x")).expect("symlink");
    let command = ParsedBootstrapCommand {
        display: "sh\\x".into(),
        executable: "sh\\x".into(),
        args: vec![
            "-c".into(),
            "head -c 4096 /dev/zero | tr '\\0' a; exit 1".into(),
        ],
    };
    let msg = execute_bootstrap_command(dir.path(), &command)
        .await
        .expect_err("exit 1")
        .to_string();
    assert!(
        msg.contains(&"a".repeat(4096)) && !msg.contains("[truncated]"),
        "{msg}"
    );
}
