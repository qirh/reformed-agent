use super::super::core_tests::{capture_ws, make_store, read_ws, write_ws};
use super::*;

#[test]
fn drift_after_undo_capture_preserves_external_edit_and_recovers_prior_write() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    let root = workspace.path();
    write_ws(root, "a", "old");
    capture_ws(&store, "session", "target");
    write_ws(root, "a", "new");
    write_ws(root, "b", "one");
    let ctx = store.context();
    let deadline = Instant::now() + ctx.limits.command_timeout;
    let prepared = prepare_restore(&ctx, "session", "target", None, deadline).expect("plan");
    let undo = capture_pre_rollback_undo(&ctx, "session", &prepared, None, &[]).expect("undo");
    let mut attempted = Vec::new();
    apply_restore_writes(
        root,
        &[],
        prepared.writes,
        &prepared.preimages,
        deadline,
        &mut attempted,
    )
    .expect("write");
    write_ws(root, "b", "two");
    assert!(matches!(
        apply_restore_deletes(
            root,
            &[],
            prepared.deletes,
            &prepared.preimages,
            deadline,
            &mut attempted
        ),
        Err(CheckpointError::WorkspaceDiverged)
    ));
    recover_attempted(
        &ctx,
        root,
        &[],
        &prepared.target_record,
        &undo.snapshot_id,
        &attempted,
    )
    .expect("recover");
    assert_eq!(read_ws(root, "a"), "new");
    assert_eq!(read_ws(root, "b"), "two");
}
