//! Regression tests locking in every bug fix and edge-case hardening made during refactoring:
//! - Stalled-source cascade in `resolve_collisions` (`Ignore` & `Fail` policies)
//! - Windows reserved names with trailing space before dot (`"CON .txt"`)
//! - Scanner hidden/system directory skipping, dotfile extension guard, and dir-only dedup
//! - Overflow-safe `Remove` / `Move` counts and `<Inc Nr>` extremes
//! - Wildcard `*` and regex `.*` under `ReplaceOccurrence::Last` (no trailing zero-length match)
//! - `UndoStore` batch ID path-traversal guard, duplicate index dedup, and rapid unique IDs
//! - `updater` comment-resilient `SHA256SUMS.txt` parsing & `html_url` HTTPS GitHub validation
//! - `preset` Windows reserved filename sanitization & traversal-safe deletion
//! - `executor` recursive self-copy guard

use barenamer::core::collision::{resolve_collisions, validate_filename};
use barenamer::core::error::CoreError;
use barenamer::core::executor::{BatchOperation, execute_plan, plan_execution};
use barenamer::core::metadata::MetadataCache;
use barenamer::core::model::{
    ApplyTo, BatchMode, ConflictPolicy, DirPool, ErrorCode, FileEntry, PreviewResult, RowStatus,
};
use barenamer::core::pipeline::{CompiledPipeline, MethodNode, RenameMethod, ReplaceOccurrence};
use barenamer::core::preset::{delete_saved_preset, preset_filename_for};
use barenamer::core::scanner::{ScanOptions, scan_paths_into};
use barenamer::core::undo::UndoStore;
use barenamer::core::updater::{parse_github_release_json, parse_sha256_for_asset};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

#[test]
fn test_collision_ignore_stalled_source_blocks_dependent_rename() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("a.txt"), b"A").unwrap();
    fs::write(tmp.path().join("b.txt"), b"B").unwrap();
    fs::write(tmp.path().join("existing.txt"), b"EXIST").unwrap();

    let mut dirs = DirPool::new();
    let d = dirs.intern(tmp.path());
    let entries = vec![
        FileEntry::new(0, d, "a.txt", false, 1, 0, 0),
        FileEntry::new(1, d, "b.txt", false, 1, 0, 0),
    ];
    let mut previews = vec![
        PreviewResult {
            new_name: Some("b.txt".into()),
            status: RowStatus::Ready,
            error: ErrorCode::None,
            extra: None,
        },
        PreviewResult {
            new_name: Some("existing.txt".into()),
            status: RowStatus::Ready,
            error: ErrorCode::None,
            extra: None,
        },
    ];

    // `b.txt -> existing.txt` is skipped due to disk collision, so `b.txt` is NOT vacated.
    // Therefore `a.txt -> b.txt` must ALSO be skipped rather than falsely marked Ready!
    let stats = resolve_collisions(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Rename,
        None,
        ConflictPolicy::Ignore,
        true,
    );
    assert_eq!(stats.changed, 0);
    assert_eq!(previews[0].status, RowStatus::Skipped);
    assert_eq!(previews[1].status, RowStatus::Skipped);
}

#[test]
fn test_collision_fail_stalled_source_flags_dependent_rename() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("a.txt"), b"A").unwrap();
    fs::write(tmp.path().join("b.txt"), b"B").unwrap();
    fs::write(tmp.path().join("existing.txt"), b"EXIST").unwrap();

    let mut dirs = DirPool::new();
    let d = dirs.intern(tmp.path());
    let entries = vec![
        FileEntry::new(0, d, "a.txt", false, 1, 0, 0),
        FileEntry::new(1, d, "b.txt", false, 1, 0, 0),
    ];
    let mut previews = vec![
        PreviewResult {
            new_name: Some("b.txt".into()),
            status: RowStatus::Ready,
            error: ErrorCode::None,
            extra: None,
        },
        PreviewResult {
            new_name: Some("existing.txt".into()),
            status: RowStatus::Ready,
            error: ErrorCode::None,
            extra: None,
        },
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
    assert_eq!(stats.conflicts, 2);
    assert_eq!(previews[0].status, RowStatus::ConflictDisk);
    assert_eq!(previews[1].status, RowStatus::ConflictDisk);
}

#[test]
fn test_validate_filename_windows_reserved_with_trailing_space_before_dot() {
    assert_eq!(
        validate_filename("CON .txt"),
        ErrorCode::ReservedWindowsName
    );
    assert_eq!(
        validate_filename("nul  .dat"),
        ErrorCode::ReservedWindowsName
    );
    assert_eq!(
        validate_filename("COM1 .log"),
        ErrorCode::ReservedWindowsName
    );
}

#[test]
fn test_scanner_into_skips_system_subdirs_and_dotfiles_without_ext() {
    let tmp = tempdir().unwrap();
    let junk_dir = tmp.path().join("$RECYCLE.BIN");
    fs::create_dir(&junk_dir).unwrap();
    fs::write(junk_dir.join("deleted.jpg"), b"x").unwrap();
    fs::write(tmp.path().join("ok.jpg"), b"y").unwrap();
    fs::write(tmp.path().join(".jpg"), b"dotfile").unwrap();

    let mut dirs = DirPool::new();
    let mut entries = Vec::new();
    let mut next_id = 1u32;

    let opts = ScanOptions {
        recursive: true,
        extensions: vec!["jpg".to_string()],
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
    assert_eq!(added, 1);
    assert_eq!(&*entries[0].name, "ok.jpg");

    // Dir-only rescan must NOT fall through and scan children when the input dir already exists.
    let sub = tmp.path().join("child_dir");
    fs::create_dir(&sub).unwrap();
    let dir_only = ScanOptions {
        recursive: true,
        extensions: Vec::new(),
        include_files: false,
        include_dirs: true,
        ignore_system_hidden: true,
    };
    let mut d_entries = Vec::new();
    let mut d_dirs = DirPool::new();
    let mut d_id = 1u32;
    assert_eq!(
        scan_paths_into(
            &[tmp.path().to_path_buf()],
            &dir_only,
            &mut d_dirs,
            &mut d_entries,
            &mut d_id
        ),
        1
    );
    assert_eq!(
        scan_paths_into(
            &[tmp.path().to_path_buf()],
            &dir_only,
            &mut d_dirs,
            &mut d_entries,
            &mut d_id
        ),
        0
    );
}

#[test]
fn test_remove_move_and_inc_nr_extreme_values_never_overflow() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Edge"));
    let entries = vec![
        FileEntry::new(0, d, "abcdef.txt", false, 10, 0, 0),
        FileEntry::new(1, d, "ghijkl.txt", false, 10, 0, 0),
    ];
    let mut cache = MetadataCache::new();

    let remove_nodes = vec![MethodNode::new(
        1,
        RenameMethod::Remove {
            start: 3,
            count: usize::MAX,
            backwards: false,
            apply_to: ApplyTo::Name,
        },
    )];
    let out_rm = CompiledPipeline::compile(&remove_nodes)
        .unwrap()
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(out_rm[0].new_name.as_deref(), Some("ab.txt"));

    let move_nodes = vec![MethodNode::new(
        2,
        RenameMethod::Move {
            start: 3,
            count: usize::MAX,
            dest: 0,
            backwards_src: false,
            backwards_dest: false,
            apply_to: ApplyTo::Name,
        },
    )];
    let out_mv = CompiledPipeline::compile(&move_nodes)
        .unwrap()
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(out_mv[0].new_name.as_deref(), Some("cdefab.txt"));

    let inc_nodes = vec![MethodNode::new(
        3,
        RenameMethod::NewName {
            pattern: "<Inc Nr:9223372036854775800:100:1>".into(),
            apply_to: ApplyTo::Name,
        },
    )];
    let out_inc = CompiledPipeline::compile(&inc_nodes)
        .unwrap()
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(
        out_inc[1].new_name.as_deref(),
        Some("9223372036854775807.txt")
    );
}

#[test]
fn test_wildcard_and_regex_last_occurrence_skip_trailing_empty_match() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Archives"));
    let entries = vec![FileEntry::new(0, d, "pack.rar", false, 10, 0, 0)];
    let mut cache = MetadataCache::new();

    let wc_last = vec![MethodNode::new(
        1,
        RenameMethod::Replace {
            find: "*".into(),
            replace_with: "zip".into(),
            is_regex: false,
            is_wildcard: true,
            case_sensitive: false,
            occurrence: ReplaceOccurrence::Last,
            apply_to: ApplyTo::Extension,
        },
    )];
    let out_wc = CompiledPipeline::compile(&wc_last)
        .unwrap()
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(out_wc[0].new_name.as_deref(), Some("pack.zip"));

    let re_last = vec![MethodNode::new(
        2,
        RenameMethod::Replace {
            find: ".*".into(),
            replace_with: "zip".into(),
            is_regex: true,
            is_wildcard: false,
            case_sensitive: false,
            occurrence: ReplaceOccurrence::Last,
            apply_to: ApplyTo::Extension,
        },
    )];
    let out_re = CompiledPipeline::compile(&re_last)
        .unwrap()
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(out_re[0].new_name.as_deref(), Some("pack.zip"));
}

#[test]
fn test_undo_traversal_guard_duplicate_index_dedup_and_rapid_unique_ids() {
    let tmp = tempdir().unwrap();
    let undo_dir = tempdir().unwrap();
    let store = UndoStore::with_dir(undo_dir.path());

    // Reject path traversal batch IDs
    assert!(matches!(
        store.load_batch("../outside"),
        Err(CoreError::InvalidUndoBatch(_))
    ));
    assert!(matches!(
        store.load_batch("sub\\batch"),
        Err(CoreError::InvalidUndoBatch(_))
    ));

    // Rapid consecutive record_batch calls must never overwrite each other
    let op_a = BatchOperation::new(
        tmp.path().join("a.txt"),
        tmp.path().join("a_new.txt"),
        false,
    );
    let op_b = BatchOperation::new(
        tmp.path().join("b.txt"),
        tmp.path().join("b_new.txt"),
        false,
    );
    fs::write(&op_a.dst, b"A").unwrap();
    fs::write(&op_b.dst, b"B").unwrap();

    let h1 = store
        .record_batch(BatchMode::Rename, &[op_a.clone(), op_b])
        .unwrap()
        .unwrap();
    let h2 = store
        .record_batch(BatchMode::Rename, &[op_a])
        .unwrap()
        .unwrap();
    assert_ne!(h1.batch_id, h2.batch_id);
    assert_eq!(store.list_batches().unwrap().len(), 2);

    // Duplicate index `[0, 0]` on a 2-item batch must undo item 0 only ONCE and keep the journal!
    let batch = store.load_batch(&h1.batch_id).unwrap();
    let report = store.execute_undo(&batch, &[0, 0], |_, _| {}).unwrap();
    assert_eq!(report.succeeded.len(), 1);
    assert_eq!(report.failed.len(), 0);
    assert!(tmp.path().join("a.txt").exists());
    assert!(tmp.path().join("b_new.txt").exists());
    assert!(
        batch.file_path.exists(),
        "partial undo with duplicate indices must keep journal"
    );
}

#[test]
fn test_updater_sha256_skips_comments_and_validates_html_url() {
    let valid_hash = "a".repeat(64);
    let sums = format!("# SHA256 checksums\nsingle_token_line\n{valid_hash}  *BaRenamer.exe\n");
    assert_eq!(
        parse_sha256_for_asset(&sums, "BaRenamer.exe").as_deref(),
        Some(valid_hash.as_str())
    );

    let malicious_html_json = r#"{
        "tag_name": "v9.9.9",
        "html_url": "https://evil.example.com/phish",
        "body": "notes",
        "draft": false,
        "prerelease": false,
        "assets": [{
            "name": "BaRenamer-v9.9.9.exe",
            "browser_download_url": "https://github.com/D9521/BaRenamer/releases/download/v9.9.9/BaRenamer-v9.9.9.exe",
            "size": 100
        }]
    }"#;
    assert!(parse_github_release_json(malicious_html_json, "0.4.0").is_err());
}

#[test]
fn test_preset_reserved_name_and_traversal_delete_guard() {
    let safe_con = preset_filename_for("CON");
    assert_eq!(safe_con, "_CON.json");
    assert_eq!(validate_filename(&safe_con), ErrorCode::None);

    let dir = tempdir().unwrap();
    assert!(delete_saved_preset(dir.path(), &dir.path().join("..")).is_err());
}

#[test]
fn test_executor_copy_dir_into_itself_fails_cleanly() {
    let tmp = tempdir().unwrap();
    let src_dir = tmp.path().join("folder");
    fs::create_dir(&src_dir).unwrap();
    fs::write(src_dir.join("file.txt"), b"hello").unwrap();

    let op = BatchOperation::new(src_dir.clone(), src_dir.join("nested_copy"), true);
    let plan = plan_execution(BatchMode::Copy, vec![op]);
    let report = execute_plan(&plan, |_, _| {});
    assert_eq!(report.succeeded.len(), 0);
    assert_eq!(report.failed.len(), 1);
}
