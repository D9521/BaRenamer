//! Real filesystem integration tests covering:
//! - Swap cycles (`a.txt <-> b.txt`), 3-way rotation cycles
//! - Shift chains (`1.txt -> 2.txt -> 3.txt`)
//! - Windows case-only renames (`foo.txt -> FOO.txt`)
//! - Cross-platform filename validation & conflict policies (`Fail`, `AppendNumber`, `Ignore`)
//! - Copy / Move modes
//! - Persistent Undo Journal with full & partial rollback + conflict safety
//! - Iterative directory scanner

use barenamer::core::collision::{resolve_collisions, validate_filename};
use barenamer::core::error::CoreError;
use barenamer::core::executor::{collect_operations, execute_plan, plan_execution};
use barenamer::core::metadata::MetadataCache;
use barenamer::core::model::{
    ApplyTo, BatchMode, ConflictPolicy, DirPool, ErrorCode, FileEntry, PreviewResult, RowStatus,
};
use barenamer::core::pipeline::{
    CaseMode, CompiledPipeline, MethodNode, RenameMethod, ReplacePair,
};
use barenamer::core::scanner::{ScanOptions, scan_paths_into};
use barenamer::core::undo::{UndoItemCheck, UndoStore};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn list_exact_filenames(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
}

fn entry_from_disk(dirs: &mut DirPool, id: u32, dir: &Path, name: &str) -> FileEntry {
    let dir_id = dirs.intern(dir);
    FileEntry::new(id, dir_id, name, false, 10, 0, 0)
}

fn ready_preview(name: &str) -> PreviewResult {
    PreviewResult {
        new_name: Some(name.into()),
        status: RowStatus::Ready,
        error: ErrorCode::None,
        extra: None,
    }
}

#[test]
fn test_swap_cycle_and_undo_zero_data_loss() {
    let tmp = tempdir().unwrap();
    let undo_dir = tempdir().unwrap();
    fs::write(tmp.path().join("a.txt"), b"CONTENT_A").unwrap();
    fs::write(tmp.path().join("b.txt"), b"CONTENT_B").unwrap();

    let mut dirs = DirPool::new();
    let entries = vec![
        entry_from_disk(&mut dirs, 0, tmp.path(), "a.txt"),
        entry_from_disk(&mut dirs, 1, tmp.path(), "b.txt"),
    ];
    let mut previews = vec![ready_preview("b.txt"), ready_preview("a.txt")];

    let stats = resolve_collisions(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Rename,
        None,
        ConflictPolicy::Fail,
        true,
    );
    assert_eq!(
        stats.conflicts, 0,
        "swap cycle must NOT be flagged as disk collision"
    );
    assert_eq!(stats.changed, 2);

    let ops = collect_operations(&entries, &dirs, &previews, BatchMode::Rename, None).unwrap();
    let plan = plan_execution(BatchMode::Rename, ops);
    assert!(
        plan.used_two_phase,
        "swap cycle must use two-phase temp rename"
    );

    let report = execute_plan(&plan, |_, _| {});
    assert_eq!(report.failed.len(), 0);
    assert_eq!(report.succeeded.len(), 2);
    assert_eq!(fs::read(tmp.path().join("a.txt")).unwrap(), b"CONTENT_B");
    assert_eq!(fs::read(tmp.path().join("b.txt")).unwrap(), b"CONTENT_A");

    // Persist Undo Journal and roll back the swap cycle cleanly!
    let store = UndoStore::with_dir(undo_dir.path());
    let header = store
        .record_batch(BatchMode::Rename, &report.succeeded)
        .unwrap()
        .unwrap();
    let loaded = store.load_batch(&header.batch_id).unwrap();
    let undo_report = store.execute_undo(&loaded, &[0, 1], |_, _| {}).unwrap();
    assert_eq!(undo_report.failed.len(), 0);
    assert!(undo_report.used_two_phase);
    assert_eq!(fs::read(tmp.path().join("a.txt")).unwrap(), b"CONTENT_A");
    assert_eq!(fs::read(tmp.path().join("b.txt")).unwrap(), b"CONTENT_B");
    assert!(
        store.list_batches().unwrap().is_empty(),
        "fully undone batch should be removed"
    );
}

#[test]
fn test_shift_chain_1_2_3_and_undo() {
    let tmp = tempdir().unwrap();
    let undo_dir = tempdir().unwrap();
    fs::write(tmp.path().join("1.txt"), b"ONE").unwrap();
    fs::write(tmp.path().join("2.txt"), b"TWO").unwrap();
    fs::write(tmp.path().join("3.txt"), b"THREE").unwrap();

    let mut dirs = DirPool::new();
    let entries = vec![
        entry_from_disk(&mut dirs, 0, tmp.path(), "1.txt"),
        entry_from_disk(&mut dirs, 1, tmp.path(), "2.txt"),
        entry_from_disk(&mut dirs, 2, tmp.path(), "3.txt"),
    ];
    let mut previews = vec![
        ready_preview("2.txt"),
        ready_preview("3.txt"),
        ready_preview("4.txt"),
    ];

    let stats = resolve_collisions(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Rename,
        None,
        ConflictPolicy::Fail,
        true,
    );
    assert_eq!(stats.conflicts, 0);

    let ops = collect_operations(&entries, &dirs, &previews, BatchMode::Rename, None).unwrap();
    let plan = plan_execution(BatchMode::Rename, ops);
    assert!(
        !plan.used_two_phase,
        "acyclic shift chain resolves via topological order without temps"
    );

    let report = execute_plan(&plan, |_, _| {});
    assert_eq!(report.failed.len(), 0);
    assert!(!tmp.path().join("1.txt").exists());
    assert_eq!(fs::read(tmp.path().join("2.txt")).unwrap(), b"ONE");
    assert_eq!(fs::read(tmp.path().join("3.txt")).unwrap(), b"TWO");
    assert_eq!(fs::read(tmp.path().join("4.txt")).unwrap(), b"THREE");

    // Undo restores 1.txt, 2.txt, 3.txt safely!
    let store = UndoStore::with_dir(undo_dir.path());
    let hdr = store
        .record_batch(BatchMode::Rename, &report.succeeded)
        .unwrap()
        .unwrap();
    let batch = store.load_batch(&hdr.batch_id).unwrap();
    let undo_rep = store.execute_undo(&batch, &[0, 1, 2], |_, _| {}).unwrap();
    assert_eq!(undo_rep.failed.len(), 0);
    assert_eq!(fs::read(tmp.path().join("1.txt")).unwrap(), b"ONE");
    assert_eq!(fs::read(tmp.path().join("2.txt")).unwrap(), b"TWO");
    assert_eq!(fs::read(tmp.path().join("3.txt")).unwrap(), b"THREE");
    assert!(!tmp.path().join("4.txt").exists());
}

#[test]
fn test_windows_case_only_rename_and_undo() {
    let tmp = tempdir().unwrap();
    let undo_dir = tempdir().unwrap();
    fs::write(tmp.path().join("foo.txt"), b"CASE_SAFE").unwrap();

    let mut dirs = DirPool::new();
    let entries = vec![entry_from_disk(&mut dirs, 0, tmp.path(), "foo.txt")];
    let nodes = vec![MethodNode::new(
        0,
        RenameMethod::NewCase {
            mode: CaseMode::Upper,
            apply_to: ApplyTo::Name,
        },
    )];
    let compiled = CompiledPipeline::compile(&nodes).unwrap();
    let mut cache = MetadataCache::new();
    let mut previews = compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();

    let stats = resolve_collisions(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Rename,
        None,
        ConflictPolicy::Fail,
        true,
    );
    assert_eq!(stats.conflicts, 0);
    assert_eq!(previews[0].new_name.as_deref(), Some("FOO.txt"));

    let ops = collect_operations(&entries, &dirs, &previews, BatchMode::Rename, None).unwrap();
    let plan = plan_execution(BatchMode::Rename, ops);
    assert!(
        plan.used_two_phase,
        "case-only rename must use two-phase temp rename on Windows"
    );

    let report = execute_plan(&plan, |_, _| {});
    assert_eq!(report.failed.len(), 0);
    assert_eq!(list_exact_filenames(tmp.path()), vec!["FOO.txt"]);
    assert_eq!(fs::read(tmp.path().join("FOO.txt")).unwrap(), b"CASE_SAFE");

    // Undo restores exact lowercase `foo.txt`
    let store = UndoStore::with_dir(undo_dir.path());
    let hdr = store
        .record_batch(BatchMode::Rename, &report.succeeded)
        .unwrap()
        .unwrap();
    let batch = store.load_batch(&hdr.batch_id).unwrap();
    let undo_rep = store.execute_undo(&batch, &[0], |_, _| {}).unwrap();
    assert_eq!(undo_rep.failed.len(), 0);
    assert_eq!(list_exact_filenames(tmp.path()), vec!["foo.txt"]);
}

#[test]
fn test_filename_validation_rules() {
    assert_eq!(validate_filename(""), ErrorCode::EmptyName);
    assert_eq!(validate_filename("   "), ErrorCode::EmptyName);
    assert_eq!(validate_filename("bad:name.txt"), ErrorCode::IllegalChar);
    assert_eq!(validate_filename("bad*name.txt"), ErrorCode::IllegalChar);
    assert_eq!(validate_filename("CON.txt"), ErrorCode::ReservedWindowsName);
    assert_eq!(validate_filename("nul"), ErrorCode::ReservedWindowsName);
    assert_eq!(
        validate_filename("LPT1.log"),
        ErrorCode::ReservedWindowsName
    );
    assert_eq!(
        validate_filename("trailing."),
        ErrorCode::TrailingDotOrSpace
    );
    assert_eq!(
        validate_filename("trailing "),
        ErrorCode::TrailingDotOrSpace
    );
    assert_eq!(validate_filename(&"a".repeat(256)), ErrorCode::NameTooLong);
    assert_eq!(validate_filename("正常檔名_2025.jpg"), ErrorCode::None);
}

#[test]
fn test_conflict_policies_fail_and_ignore() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("a.txt"), b"A").unwrap();
    fs::write(tmp.path().join("b.txt"), b"B").unwrap();
    fs::write(tmp.path().join("same.txt"), b"EXISTING").unwrap();

    let mut dirs = DirPool::new();
    let entries = vec![
        entry_from_disk(&mut dirs, 0, tmp.path(), "a.txt"),
        entry_from_disk(&mut dirs, 1, tmp.path(), "b.txt"),
    ];
    let base_previews = vec![ready_preview("same.txt"), ready_preview("same.txt")];

    // 1. Fail policy blocks execution
    let mut p_fail = base_previews.clone();
    let st_fail = resolve_collisions(
        &entries,
        &dirs,
        &mut p_fail,
        BatchMode::Rename,
        None,
        ConflictPolicy::Fail,
        true,
    );
    assert_eq!(st_fail.conflicts, 2);
    let err = collect_operations(&entries, &dirs, &p_fail, BatchMode::Rename, None).unwrap_err();
    assert!(matches!(err, CoreError::UnresolvedConflicts { count: 2 }));

    // 2. Ignore policy skips both since `same.txt` already exists on disk
    let mut p_ign = base_previews;
    let st_ign = resolve_collisions(
        &entries,
        &dirs,
        &mut p_ign,
        BatchMode::Rename,
        None,
        ConflictPolicy::Ignore,
        true,
    );
    assert_eq!(st_ign.conflicts, 0);
    assert_eq!(st_ign.changed, 0);
    assert_eq!(p_ign[0].status, RowStatus::Skipped);
    assert_eq!(p_ign[1].status, RowStatus::Skipped);
}

#[test]
fn test_conflict_policy_append_number() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("a.txt"), b"A").unwrap();
    fs::write(tmp.path().join("b.txt"), b"B").unwrap();
    fs::write(tmp.path().join("same.txt"), b"EXISTING").unwrap();

    let mut dirs = DirPool::new();
    let entries = vec![
        entry_from_disk(&mut dirs, 0, tmp.path(), "a.txt"),
        entry_from_disk(&mut dirs, 1, tmp.path(), "b.txt"),
    ];
    let mut p_app = vec![ready_preview("same.txt"), ready_preview("same.txt")];

    let st_app = resolve_collisions(
        &entries,
        &dirs,
        &mut p_app,
        BatchMode::Rename,
        None,
        ConflictPolicy::AppendNumber,
        true,
    );
    assert_eq!(st_app.conflicts, 0);
    assert_eq!(st_app.changed, 2);
    assert_eq!(p_app[0].new_name.as_deref(), Some("same_1.txt"));
    assert_eq!(p_app[1].new_name.as_deref(), Some("same_2.txt"));
    assert_eq!(p_app[0].status, RowStatus::AutoResolved);

    let ops = collect_operations(&entries, &dirs, &p_app, BatchMode::Rename, None).unwrap();
    let plan = plan_execution(BatchMode::Rename, ops);
    let rep = execute_plan(&plan, |_, _| {});
    assert_eq!(rep.failed.len(), 0);
    assert_eq!(fs::read(tmp.path().join("same.txt")).unwrap(), b"EXISTING");
    assert_eq!(fs::read(tmp.path().join("same_1.txt")).unwrap(), b"A");
    assert_eq!(fs::read(tmp.path().join("same_2.txt")).unwrap(), b"B");
}

#[test]
fn test_partial_undo_copy_mode() {
    let src_dir = tempdir().unwrap();
    let dst_dir = tempdir().unwrap();
    let undo_dir = tempdir().unwrap();
    let store = UndoStore::with_dir(undo_dir.path());

    fs::write(src_dir.path().join("f1.txt"), b"1").unwrap();
    fs::write(src_dir.path().join("f2.txt"), b"2").unwrap();
    fs::write(src_dir.path().join("f3.txt"), b"3").unwrap();

    let mut dirs = DirPool::new();
    let entries = vec![
        entry_from_disk(&mut dirs, 0, src_dir.path(), "f1.txt"),
        entry_from_disk(&mut dirs, 1, src_dir.path(), "f2.txt"),
        entry_from_disk(&mut dirs, 2, src_dir.path(), "f3.txt"),
    ];
    let mut previews = vec![
        PreviewResult::default(),
        PreviewResult::default(),
        PreviewResult::default(),
    ];
    resolve_collisions(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Copy,
        Some(dst_dir.path()),
        ConflictPolicy::Fail,
        true,
    );
    let ops = collect_operations(
        &entries,
        &dirs,
        &previews,
        BatchMode::Copy,
        Some(dst_dir.path()),
    )
    .unwrap();
    let plan = plan_execution(BatchMode::Copy, ops);
    let rep = execute_plan(&plan, |_, _| {});
    assert_eq!(rep.succeeded.len(), 3);
    assert!(src_dir.path().join("f1.txt").exists());
    assert!(dst_dir.path().join("f1.txt").exists());

    let copy_hdr = store
        .record_batch(BatchMode::Copy, &rep.succeeded)
        .unwrap()
        .unwrap();
    let copy_batch = store.load_batch(&copy_hdr.batch_id).unwrap();
    let partial_undo = store.execute_undo(&copy_batch, &[0, 2], |_, _| {}).unwrap();
    assert_eq!(partial_undo.succeeded.len(), 2);
    assert!(!dst_dir.path().join("f1.txt").exists());
    assert!(dst_dir.path().join("f2.txt").exists());
    assert!(!dst_dir.path().join("f3.txt").exists());
}

#[test]
fn test_move_mode_and_undo_conflict_guard() {
    let src_dir = tempdir().unwrap();
    let move_dst = tempdir().unwrap();
    let undo_dir = tempdir().unwrap();
    let store = UndoStore::with_dir(undo_dir.path());

    fs::write(src_dir.path().join("f1.txt"), b"1").unwrap();
    fs::write(src_dir.path().join("f2.txt"), b"2").unwrap();
    fs::write(src_dir.path().join("f3.txt"), b"3").unwrap();

    let mut dirs = DirPool::new();
    let entries = vec![
        entry_from_disk(&mut dirs, 0, src_dir.path(), "f1.txt"),
        entry_from_disk(&mut dirs, 1, src_dir.path(), "f2.txt"),
        entry_from_disk(&mut dirs, 2, src_dir.path(), "f3.txt"),
    ];
    let mut previews_move = vec![
        ready_preview("m1.txt"),
        PreviewResult::default(),
        PreviewResult::default(),
    ];
    resolve_collisions(
        &entries,
        &dirs,
        &mut previews_move,
        BatchMode::Move,
        Some(move_dst.path()),
        ConflictPolicy::Fail,
        true,
    );
    let ops_m = collect_operations(
        &entries,
        &dirs,
        &previews_move,
        BatchMode::Move,
        Some(move_dst.path()),
    )
    .unwrap();
    let rep_m = execute_plan(&plan_execution(BatchMode::Move, ops_m), |_, _| {});
    assert_eq!(rep_m.succeeded.len(), 3);
    assert!(!src_dir.path().join("f1.txt").exists());
    assert!(move_dst.path().join("m1.txt").exists());

    // Create a new file blocking `src_dir/f1.txt` before undo
    fs::write(src_dir.path().join("f1.txt"), b"NEW_USER_FILE").unwrap();
    let move_hdr = store
        .record_batch(BatchMode::Move, &rep_m.succeeded)
        .unwrap()
        .unwrap();
    let move_batch = store.load_batch(&move_hdr.batch_id).unwrap();
    let checks = store.check_undo(&move_batch, &[0, 1, 2]);
    assert_eq!(checks[0].1, UndoItemCheck::TargetAlreadyExists);
    assert_eq!(checks[1].1, UndoItemCheck::Ready);

    let undo_m = store
        .execute_undo(&move_batch, &[0, 1, 2], |_, _| {})
        .unwrap();
    assert_eq!(undo_m.succeeded.len(), 2);
    assert_eq!(undo_m.failed.len(), 1);
    assert_eq!(
        fs::read(src_dir.path().join("f1.txt")).unwrap(),
        b"NEW_USER_FILE"
    );
    assert!(src_dir.path().join("f2.txt").exists());
}

#[test]
fn test_scanner_recursive_filter_and_dedup() {
    let tmp = tempdir().unwrap();
    let sub = tmp.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(tmp.path().join("a.jpg"), b"1").unwrap();
    fs::write(tmp.path().join("b.txt"), b"2").unwrap();
    fs::write(sub.join("c.JPG"), b"3").unwrap();

    let mut dirs = DirPool::new();
    let mut entries = Vec::new();
    let mut next_id = 1u32;

    let opts = ScanOptions {
        recursive: true,
        extensions: ScanOptions::parse_extensions("jpg, png"),
        include_files: true,
        include_dirs: false,
        ignore_system_hidden: true,
    };

    let added = scan_paths_into(
        &[tmp.path().to_path_buf()],
        &opts,
        &mut dirs,
        &mut entries,
        &mut next_id,
    );
    assert_eq!(added, 2);
    assert_eq!(entries.len(), 2);

    // Re-scanning the same path adds 0 duplicates
    let added_again = scan_paths_into(
        &[tmp.path().to_path_buf()],
        &opts,
        &mut dirs,
        &mut entries,
        &mut next_id,
    );
    assert_eq!(added_again, 0);

    // Also verify ListReplace on scanned entries works end-to-end
    let nodes = vec![MethodNode::new(
        0,
        RenameMethod::ListReplace {
            pairs: vec![ReplacePair {
                find: "a".into(),
                replace_with: "alpha".into(),
            }],
            case_sensitive: false,
            is_regex: false,
            apply_to: ApplyTo::Name,
        },
    )];
    let compiled = CompiledPipeline::compile(&nodes).unwrap();
    let mut cache = MetadataCache::new();
    let previews = compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert!(
        previews
            .iter()
            .any(|p| p.new_name.as_deref() == Some("alpha.jpg"))
    );
}
