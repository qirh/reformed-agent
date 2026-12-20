use super::*;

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
