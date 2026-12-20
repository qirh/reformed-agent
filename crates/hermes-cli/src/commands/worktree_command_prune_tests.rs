use super::*;

#[test]
fn prune_preserves_a_clean_unfinished_merge() {
    let (_tmp, root) = repo();
    let tree = new_tree(&root, "merging");
    run_git(&root, &["commit", "--allow-empty", "-m", "empty"]);
    run_git(&tree.path, &["merge", "--no-ff", "--no-commit", "main"]);
    assert_eq!(run_git(&tree.path, &["status", "--porcelain"]), "");
    for args in [&["prune", "--dry-run"][..], &["prune"]] {
        let result = text(args, &root, None);
        assert!(result.contains("Git operation in progress"), "{result}");
        assert_eq!(
            run_git(&tree.path, &["rev-parse", "MERGE_HEAD"]),
            run_git(&root, &["rev-parse", "HEAD"])
        );
    }
}

#[test]
fn prune_preserves_edits_hidden_by_index_flags() {
    let (_tmp, root) = repo();
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let tree = new_tree(&root, flag);
        run_git(&tree.path, &["update-index", flag, "a.txt"]);
        let file = tree.path.join("a.txt");
        std::fs::write(&file, "edited").unwrap();
        assert_eq!(run_git(&tree.path, &["status", "--porcelain"]), "");
        let result = text(&["prune"], &root, None);
        assert!(
            result.contains("cannot verify all tracked files"),
            "{result}"
        );
        assert_eq!(std::fs::read_to_string(file).unwrap(), "edited");
    }
}

#[cfg(unix)]
#[test]
fn repository_paths_are_never_trimmed_or_replaced() {
    use std::os::unix::ffi::OsStrExt;
    let (_tmp, root) = repo();
    let sibling = root.with_file_name("proj ");
    std::fs::create_dir(&sibling).unwrap();
    run_git(&sibling, &["init", "-q"]);
    assert_eq!(repo_root(&sibling).unwrap(), Some(sibling.clone()));
    let invalid = root.with_file_name(OsStr::from_bytes(b"proj\xff"));
    std::fs::rename(sibling, &invalid).unwrap();
    assert!(repo_root(&invalid).is_err());
}

/// `worktree remove` deletes ignored files without asking, and the
/// repository's config can hide untracked ones from a plain status.
#[test]
fn prune_keeps_a_tree_with_ignored_or_hidden_untracked_files() {
    let (_tmp, root) = repo();
    let ignored = new_tree(&root, "ignored");
    let common = run_git(&root, &["rev-parse", "--git-common-dir"]);
    std::fs::write(root.join(common).join("info/exclude"), "*.secret\n").unwrap();
    std::fs::write(ignored.path.join("valuable.secret"), "key").unwrap();
    let hidden = new_tree(&root, "hidden");
    run_git(&root, &["config", "status.showUntrackedFiles", "no"]);
    std::fs::write(hidden.path.join("notes.txt"), "work").unwrap();

    let done = text(&["prune"], &root, None);

    assert!(done.contains("Nothing to reclaim"), "{done}");
    assert!(ignored.path.join("valuable.secret").exists());
    assert!(hidden.path.join("notes.txt").exists());
}

#[cfg(unix)]
#[test]
fn prune_never_follows_a_linked_worktrees_folder_or_tree() {
    let (tmp, root) = repo();
    let victim = new_tree(&root, "victim");
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let moved = outside.join("victim");
    let (from, to) = (victim.path.to_str().unwrap(), moved.to_str().unwrap());
    run_git(&root, &["worktree", "move", from, to]);
    std::os::unix::fs::symlink(&moved, &victim.path).unwrap();

    let done = text(&["prune"], &root, None);
    assert!(done.contains("victim: a link, not a folder"), "{done}");
    assert!(moved.join("a.txt").exists());

    std::fs::remove_file(&victim.path).unwrap();
    std::fs::remove_dir(root.join(".worktrees")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join(".worktrees")).unwrap();
    let err = worktree(&args(&["prune"]), &root, None).unwrap_err();
    assert!(err.contains("is not a folder in the repository"), "{err}");
    assert!(moved.join("a.txt").exists());
    assert!(branches(&root).contains("hermes/victim"));
}

/// A `worktree add` that fails part way, or is killed on timeout, may leave
/// files the user wants: nothing is forced away. Here git refuses a path a
/// missing tree is still registered at, which `worktree remove --force`
/// would have unregistered.
#[test]
fn a_failed_create_forces_nothing_away() {
    let (_tmp, root) = repo();
    let stale = root.join(".worktrees/gone");
    run_git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "kept",
            stale.to_str().unwrap(),
        ],
    );
    std::fs::remove_dir_all(&stale).unwrap();

    let err = create(&root, "gone").unwrap_err();

    assert!(!root.join(".gitignore").exists());
    assert!(err.contains("Failed to create worktree"), "{err}");
    let listed = run_git(&root, &["worktree", "list", "--porcelain"]);
    assert!(listed.contains(".worktrees/gone"), "{listed}");
    assert!(err.contains("branch hermes/gone"), "{err}");
    assert_eq!(branches(&root), "hermes/gone\nkept\nmain");
}

#[test]
fn prune_keeps_a_branch_git_calls_unmerged_and_every_tree_without_a_trunk() {
    let (_tmp, root) = repo();
    run_git(&root, &["branch", "dev"]);
    run_git(&root, &["commit", "-q", "--allow-empty", "-m", "on main"]);
    run_git(&root, &["checkout", "-q", "dev"]);
    let tree = new_tree(&root, "x");
    run_git(&tree.path, &["reset", "-q", "--hard", "main"]);
    let done = text(&["prune"], &root, None);
    assert!(
        done.contains("removed x (branch hermes/x kept: not fully merged)"),
        "{done}"
    );

    let (_tmp, root) = repo();
    run_git(&root, &["branch", "-m", "main", "dev"]);
    new_tree(&root, "y");
    let done = text(&["prune"], &root, None);
    assert!(done.contains("y: no trunk to compare with"), "{done}");
}

#[test]
fn git_bash_paths_become_drive_paths_on_windows_only() {
    for (text, want) in [
        ("/c/Users/r", r"C:\Users\r"),
        ("/cygdrive/d/a/b", r"D:\a\b"),
        ("/mnt/e/x", r"E:\x"),
        ("/c", "/c"),
        ("/home/x", "/home/x"),
        ("/cygdrive/home", "/cygdrive/home"),
        ("C:/x/y", "C:/x/y"),
    ] {
        assert_eq!(git_bash_path(text, true), PathBuf::from(want), "{text}");
    }
    assert_eq!(git_bash_path("/c/x", false), PathBuf::from("/c/x"));
}

async fn fixture_app(tmp: &Path) -> App {
    use clap::Parser;
    let cfg = tmp.join("config");
    tokio::fs::create_dir_all(&cfg).await.unwrap();
    let cli = crate::cli::Cli::try_parse_from([
        "hermes",
        "-C",
        &cfg.display().to_string(),
        "--ignore-user-config",
        "--ignore-rules",
    ])
    .unwrap();
    let mut app = App::new(cli).await.unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(tx.into()));
    app
}

#[tokio::test]
async fn entering_a_tree_preserves_the_previous_selection_on_failure() {
    let _lock = test_env_lock::lock_async().await;
    let (tmp, root) = repo();
    let mut app = fixture_app(tmp.path()).await;
    let tree = Active {
        path: root,
        branch: "hermes/here".into(),
    };
    let missing = Active {
        path: tmp.path().join("gone"),
        branch: "hermes/gone".into(),
    };
    let out = enter(&mut app, missing, "made".into());
    assert!(
        out.starts_with("made\n  ⚠ Created worktree but could not enter it:"),
        "{out}"
    );
    assert!(app.active_worktree.is_none());
    let out = enter(&mut app, tree.clone(), "made".into());
    assert!(out.contains("✅ Worktree ready:") && out.contains("Terminal and file tools"));
    app.force_model_rebuild_failure_for_test(&app.current_model.clone());
    assert!(app
        .enter_worktree(Active {
            path: tmp.path().into(),
            branch: "other".into()
        })
        .is_err());
    assert_eq!(app.active_worktree, Some(tree));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_command_creates_and_enters_a_tree_from_the_session_folder() {
    let _lock = test_env_lock::lock_async().await;
    let before = std::env::current_dir().unwrap();
    let env_before = std::env::var_os("TERMINAL_CWD");
    let (tmp, root) = repo();
    let mut app = fixture_app(tmp.path()).await;
    let other = app.clone();
    app.enter_worktree(Active {
        path: root.clone(),
        branch: "main".into(),
    })
    .unwrap();

    super::super::super::handle_slash_command(&mut app, "/worktree", &["new", "e2e"])
        .await
        .unwrap();
    super::super::super::handle_slash_command(&mut app, "/worktree", &[])
        .await
        .unwrap();
    let moved = std::env::current_dir().unwrap();
    let active = app.active_worktree.clone();

    let wt = root.join(".worktrees").join("e2e");
    assert_eq!(moved, before);
    assert_eq!(std::env::var_os("TERMINAL_CWD"), env_before);
    assert!(other.active_worktree.is_none());
    assert_eq!(app.agent.config.workspace_dir.as_ref(), Some(&wt));
    assert_eq!(
        super::super::super::diff_command::session_cwd(&app).unwrap(),
        wt
    );
    assert_eq!(active.as_ref().unwrap().path, wt);
    assert_eq!(
        active.map(|tree| tree.branch).as_deref(),
        Some("hermes/e2e")
    );
    let shown: Vec<String> = app
        .ui_messages
        .iter()
        .filter_map(|m| m.message.content.clone())
        .collect();
    assert!(
        shown.iter().any(|t| t.contains("✅ Worktree ready:")),
        "{shown:?}"
    );
    assert!(
        shown.iter().any(|t| t.contains("Active worktree:")),
        "{shown:?}"
    );
    assert!(super::super::super::SLASH_COMMANDS
        .iter()
        .any(|(name, _)| *name == "/worktree"));
    assert_worktree_tools(&app, &wt, &root);
    super::super::super::handle_slash_command(&mut app, "/diff", &["a.txt"])
        .await
        .unwrap();
    assert!(app.ui_messages.iter().any(|m| m
        .message
        .content
        .as_deref()
        .is_some_and(|text| text.contains("only-in-linked-tree"))));
    tokio::fs::write(wt.join("AGENTS.md"), "linked project instructions")
        .await
        .unwrap();
    super::super::super::handle_slash_command(&mut app, "/init", &[])
        .await
        .unwrap();
    assert!(app
        .take_pending_agent_seed()
        .unwrap()
        .contains("linked project instructions"));
    let mut failed = app.clone();
    failed.force_model_rebuild_failure_for_test(&failed.current_model.clone());
    failed.resume_session_id("failed".into());
    assert!(failed.check_tool_snapshot_sync(true).is_err());
    app.resume_session_id("fresh".into());
    assert!(app.active_worktree.is_none());
    assert!(app.agent.config.workspace_dir.is_none());
}

fn assert_worktree_tools(app: &App, wt: &Path, root: &Path) {
    use serde_json::json;
    let call = |name: &str, params| {
        let entry = app.agent.tool_registry.get(name).expect(name);
        (entry.handler)(params).unwrap()
    };
    std::fs::write(wt.join("a.txt"), "only-in-linked-tree\n").unwrap();
    let read = call("read_file", json!({"path": "a.txt"}));
    assert!(read.contains("only-in-linked-tree"), "{read}");
    let denied = call("read_file", json!({"path": ".env"}));
    assert!(denied.to_lowercase().contains("denied"), "{denied}");
    let search = call("search_files", json!({"pattern": "only-in-linked-tree"}));
    assert!(search.contains("a.txt"), "{search}");
    let files = call(
        "search_files",
        json!({"pattern": "a.txt", "target": "files"}),
    );
    assert!(files.contains("a.txt"), "{files}");
    let shell = call("terminal", json!({"command": "git branch --show-current"}));
    assert!(shell.contains("hermes/e2e"), "{shell}");
    let wrote = call(
        "write_file",
        json!({"path":"worktree-only.txt","content":"new"}),
    );
    assert!(wt.join("worktree-only.txt").exists(), "{wrote}");
    assert!(!root.join("worktree-only.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "hello\n"
    );
    assert!(hermes_core::traits::tool_worktree().is_none());
}
