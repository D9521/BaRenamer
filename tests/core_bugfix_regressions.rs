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

use barenamer::core::cli::{parse_cli_args, run_headless_cli};
use barenamer::core::collision::{resolve_collisions, validate_filename};
use barenamer::core::config::{AppConfig, StorageLayout};
use barenamer::core::csv_io::{CsvMatchMode, CsvTable, format_preview_csv};
use barenamer::core::error::CoreError;
use barenamer::core::executor::{BatchOperation, execute_plan, plan_execution};
use barenamer::core::metadata::{LazyMeta, MetadataCache};
use barenamer::core::model::{
    ApplyTo, BatchMode, ConflictPolicy, DirPool, ErrorCode, FileEntry, PreviewResult, RowStatus,
};
use barenamer::core::pipeline::{
    CompiledPipeline, MethodNode, PipelineHistory, RenameMethod, ReplaceOccurrence,
};
use barenamer::core::preset::{PresetFile, delete_saved_preset, preset_filename_for, save_preset};
use barenamer::core::regex_tools::inspect_regex_match;
use barenamer::core::scanner::{ScanOptions, scan_paths_into};
use barenamer::core::shell_ext::normalize_shell_arg_path;
use barenamer::core::tags::{TagContext, TagTemplate};
use barenamer::core::undo::{UndoItemCheck, UndoStore};
use barenamer::core::updater::{
    ReleaseInfo, SemVer, apply_staged_executable, apply_verified_staged_executable,
    compute_file_sha256, download_and_verify_release, parse_github_release_json,
    parse_sha256_for_asset, staging_exe_path, validate_https_github_url,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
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

#[test]
fn test_undo_stalled_chain_propagates_and_prevents_data_loss() {
    let tmp = tempdir().unwrap();
    let f1 = tmp.path().join("1.txt");
    let f2 = tmp.path().join("2.txt");
    let f3 = tmp.path().join("3.txt");
    let f4 = tmp.path().join("4.txt");

    // Simulate post-batch disk state after shift chain (1->2, 2->3, 3->4):
    // 2.txt, 3.txt, 4.txt exist AND an external file now occupies 1.txt.
    fs::write(&f1, b"EXTERNAL_1").unwrap();
    fs::write(&f2, b"ORIG_1").unwrap();
    fs::write(&f3, b"ORIG_2").unwrap();
    fs::write(&f4, b"ORIG_3").unwrap();

    let undo_dir = tmp.path().join("undo");
    let store = UndoStore::with_dir(&undo_dir);
    let header = store
        .record_batch(
            BatchMode::Rename,
            &[
                BatchOperation::new(f1.clone(), f2.clone(), false),
                BatchOperation::new(f2.clone(), f3.clone(), false),
                BatchOperation::new(f3.clone(), f4.clone(), false),
            ],
        )
        .unwrap()
        .unwrap();

    let batch = store.load_batch(&header.batch_id).unwrap();
    let checks = store.check_undo(&batch, &[0, 1, 2]);
    assert_eq!(
        checks,
        vec![
            (0, UndoItemCheck::TargetAlreadyExists),
            (1, UndoItemCheck::TargetAlreadyExists),
            (2, UndoItemCheck::TargetAlreadyExists),
        ],
        "blocking 1.txt must cascade across the entire shift chain"
    );

    let report = store.execute_undo(&batch, &[0, 1, 2], |_, _| {}).unwrap();
    assert_eq!(report.succeeded.len(), 0);
    assert_eq!(report.failed.len(), 3);
    // Every single file on disk must remain untouched!
    assert_eq!(fs::read(&f1).unwrap(), b"EXTERNAL_1");
    assert_eq!(fs::read(&f2).unwrap(), b"ORIG_1");
    assert_eq!(fs::read(&f3).unwrap(), b"ORIG_2");
    assert_eq!(fs::read(&f4).unwrap(), b"ORIG_3");
}

#[test]
fn test_undo_missing_head_still_allows_unblocked_successor() {
    let tmp = tempdir().unwrap();
    let f1 = tmp.path().join("1.txt");
    let f2 = tmp.path().join("2.txt");
    let f3 = tmp.path().join("3.txt");

    // 2.txt was deleted externally; 3.txt still exists and can safely move back to 2.txt.
    fs::write(&f3, b"ORIG_2").unwrap();

    let store = UndoStore::with_dir(tmp.path().join("undo"));
    let header = store
        .record_batch(
            BatchMode::Rename,
            &[
                BatchOperation::new(f1, f2.clone(), false),
                BatchOperation::new(f2.clone(), f3.clone(), false),
            ],
        )
        .unwrap()
        .unwrap();
    let batch = store.load_batch(&header.batch_id).unwrap();
    let checks = store.check_undo(&batch, &[0, 1]);
    assert_eq!(
        checks,
        vec![
            (0, UndoItemCheck::MissingCurrentFile),
            (1, UndoItemCheck::Ready),
        ]
    );
    let report = store.execute_undo(&batch, &[0, 1], |_, _| {}).unwrap();
    assert_eq!(report.succeeded.len(), 1);
    assert_eq!(fs::read(&f2).unwrap(), b"ORIG_2");
    assert!(!f3.exists());
}

#[test]
fn test_pipeline_history_empty_stack_guards_preserve_methods() {
    let mut history = PipelineHistory::default();
    let mut methods = vec![MethodNode::new(
        1,
        RenameMethod::Add {
            text: "prefix_".into(),
            position: 0,
            backwards: false,
            apply_to: ApplyTo::Name,
        },
    )];

    assert!(!history.can_undo());
    assert!(!history.can_redo());
    // Caller checking can_undo/can_redo before taking preserves methods.
    if history.can_undo() {
        let taken = std::mem::take(&mut methods);
        if let Some(prev) = history.undo(taken) {
            methods = prev;
        }
    }
    assert_eq!(methods.len(), 1);

    // Direct call on empty stack returns None cleanly.
    assert!(history.undo(Vec::new()).is_none());
    assert!(history.redo(Vec::new()).is_none());
}

#[test]
fn test_executor_timestamp_failure_keeps_undo_record_synced() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("readonly_src.txt");
    let dst = tmp.path().join("readonly_dst.txt");
    fs::write(&src, b"DATA").unwrap();

    // Mark file read-only so rename succeeds on Windows, while opening with write(true)
    // to change timestamps fails with PermissionDenied.
    let mut perms = fs::metadata(&src).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&src, perms).unwrap();

    let mut op = BatchOperation::new(src.clone(), dst.clone(), false);
    op.old_modified_secs = Some(1_700_000_000);
    op.new_modified_secs = Some(1_700_003_600);

    let plan = plan_execution(BatchMode::Rename, vec![op]);
    let report = execute_plan(&plan, |_, _| {});

    assert!(!src.exists());
    assert!(dst.exists());
    // Path change is recorded in `succeeded` with timestamps cleared so undo remains accurate.
    assert_eq!(report.succeeded.len(), 1);
    assert_eq!(report.succeeded[0].src, src);
    assert_eq!(report.succeeded[0].dst, dst);
    assert!(!report.succeeded[0].has_timestamp_change());

    // Restore writable attribute so tempdir cleanup succeeds on Windows.
    let mut reset = fs::metadata(&dst).unwrap().permissions();
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "test fixture cleanup on Windows"
    )]
    reset.set_readonly(false);
    fs::set_permissions(&dst, reset).unwrap();
}

#[test]
fn test_dynamic_target_dir_preserves_drive_root_and_escapes_reserved_names() {
    let mut dirs = DirPool::new();
    let d_id = dirs.intern(Path::new(r"C:\Photos"));
    let entry = FileEntry::new(1, d_id, "CON", false, 10, 0, 0);
    let meta = LazyMeta::default();
    let ctx = TagContext {
        entry: &entry,
        dirs: &dirs,
        current_stem: "CON",
        current_ext: "",
        global_seq_index: 0,
        dir_seq_index: 0,
        meta: Some(&meta),
        modified_dt: None,
        created_dt: None,
        now_dt: None,
        rand_seed: 0,
        csv_table: None,
    };

    // Drive root with empty trailing tag must stay `D:\`, never drive-relative `D:`.
    let root_tpl = TagTemplate::parse(r"D:\<Ext>");
    let mut root_out = String::new();
    root_tpl.render_target_dir_into(&ctx, &mut root_out);
    assert_eq!(root_out, format!("D:{}", std::path::MAIN_SEPARATOR));

    // Reserved Windows device name in dynamic tag segment must be prefixed with `_`.
    let res_tpl = TagTemplate::parse(r"D:\Archive\<Name>\NUL");
    let mut res_out = String::new();
    res_tpl.render_target_dir_into(&ctx, &mut res_out);
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(res_out, format!("D:{sep}Archive{sep}_CON{sep}_NUL"));
}

#[test]
fn test_csv_formula_injection_neutralized_and_match_mode_switch_reuses_table() {
    let mut dirs = DirPool::new();
    let d_id = dirs.intern(Path::new(r"C:\Test"));
    let entries = vec![
        FileEntry::new(1, d_id, "=cmd|' /C calc'!A0.txt", false, 10, 0, 0),
        FileEntry::new(2, d_id, "+SUM(1,2).txt", false, 10, 0, 0),
        FileEntry::new(3, d_id, "-flag.txt", false, 10, 0, 0),
        FileEntry::new(4, d_id, "@macro.txt", false, 10, 0, 0),
        FileEntry::new(5, d_id, "normal.txt", false, 10, 0, 0),
    ];
    let previews = vec![PreviewResult::default(); entries.len()];
    let csv = format_preview_csv(&entries, &dirs, &previews, None);

    assert!(csv.contains("'=cmd|' /C calc'!A0.txt"));
    assert!(csv.contains("\"'+SUM(1,2).txt\""));
    assert!(csv.contains("'-flag.txt"));
    assert!(csv.contains("'@macro.txt"));
    assert!(csv.contains(",normal.txt,"));
    assert!(!csv.contains(",'normal.txt,"));

    let mut tbl = CsvTable::parse(
        "test.csv",
        "old,new\na.txt,b.txt\n",
        true,
        CsvMatchMode::ByRowOrder,
    );
    tbl.set_match_mode(CsvMatchMode::ByFilenameColumn);
    assert_eq!(tbl.match_mode, CsvMatchMode::ByFilenameColumn);
    assert_eq!(tbl.row_count(), 1);
}

#[test]
fn test_undo_journal_rejects_traversal_header_and_huge_item_count() {
    let tmp = tempdir().unwrap();
    let outside = tmp.path().join("outside.jsonl");
    fs::write(&outside, b"KEEP_ME").unwrap();

    let undo_dir = tmp.path().join("undo");
    fs::create_dir_all(&undo_dir).unwrap();

    // Malicious journal with path-traversal batch_id in JSON header.
    let bad_path = undo_dir.join("forged.jsonl");
    fs::write(
        &bad_path,
        r#"{"version":1,"batch_id":"../outside","timestamp_unix":1,"mode":"Rename","item_count":1}
"#,
    )
    .unwrap();

    // Malicious journal with huge item_count (usize::MAX) must NOT OOM load_batch.
    let huge_id = "100_000000000_0001";
    let huge_path = undo_dir.join(format!("{huge_id}.jsonl"));
    fs::write(
        &huge_path,
        format!(
            "{{\"version\":1,\"batch_id\":\"{huge_id}\",\"timestamp_unix\":100,\"mode\":\"Rename\",\"item_count\":{}}}\n",
            usize::MAX
        ),
    )
    .unwrap();

    let store = UndoStore::with_dir(&undo_dir).with_limits(1, 30);
    let listed = store.list_batches().unwrap();
    assert!(
        listed.iter().all(|h| h.batch_id != "../outside"),
        "list_batches must ignore headers with invalid batch_id"
    );

    let loaded = store.load_batch(huge_id).unwrap();
    assert_eq!(loaded.operations.len(), 0);

    // Trigger prune via recording a new batch; outside.jsonl must never be touched.
    let f_a = tmp.path().join("a.txt");
    let f_b = tmp.path().join("b.txt");
    let _ = store
        .record_batch(BatchMode::Rename, &[BatchOperation::new(f_a, f_b, false)])
        .unwrap();
    assert!(
        outside.exists(),
        "prune must never delete files outside undo_dir"
    );
}

#[test]
fn test_updater_hardening_port_and_mandatory_sha256() {
    assert!(validate_https_github_url("https://api.github.com:443/repos/D9521/BaRenamer").is_ok());
    assert!(
        validate_https_github_url("https://api.github.com:8443/repos/D9521/BaRenamer").is_err()
    );
    assert!(validate_https_github_url("https://api.github.com@evil.com/x").is_err());

    let tmp = tempdir().unwrap();
    let exe_path = tmp.path().join("BaRenamer.exe");
    fs::write(&exe_path, b"MZ_FAKE").unwrap();
    let info_without_sums = ReleaseInfo {
        tag_name: "v9.9.9".to_string(),
        version: SemVer::parse("9.9.9").unwrap(),
        html_url: "https://github.com/D9521/BaRenamer/releases/tag/v9.9.9".to_string(),
        notes: String::new(),
        exe_asset_name: "BaRenamer.exe".to_string(),
        exe_download_url:
            "https://github.com/D9521/BaRenamer/releases/download/v9.9.9/BaRenamer.exe".to_string(),
        exe_size: 100,
        sha256sums_url: None,
    };
    let cancel = AtomicBool::new(false);
    let err =
        download_and_verify_release(&info_without_sums, &exe_path, &cancel, |_, _| {}).unwrap_err();
    assert!(err.contains("SHA256SUMS.txt"));

    let other_dir = tempdir().unwrap();
    let outside_staged = other_dir.path().join("BaRenamer.exe.new");
    fs::write(&outside_staged, b"MZ_OUTSIDE").unwrap();
    assert!(apply_staged_executable(&exe_path, &outside_staged).is_err());
}

#[test]
fn test_config_and_preset_skip_redundant_disk_writes_and_sanitize_bounds() {
    let tmp = tempdir().unwrap();
    let cfg_path = tmp.path().join("config.json");

    let cfg = AppConfig::default();
    cfg.save_to(&cfg_path).unwrap();
    let mtime_before = fs::metadata(&cfg_path).unwrap().modified().unwrap();

    // Sleep briefly so an actual rewrite would produce a newer timestamp.
    std::thread::sleep(std::time::Duration::from_millis(25));
    cfg.save_to(&cfg_path).unwrap();
    let mtime_after = fs::metadata(&cfg_path).unwrap().modified().unwrap();
    assert_eq!(
        mtime_before, mtime_after,
        "identical config must not rewrite disk"
    );

    // Preset dirty-check skips identical write too.
    let preset_path = tmp.path().join("preset.json");
    let preset = PresetFile::new("Demo", Vec::new());
    save_preset(&preset_path, &preset).unwrap();
    let pm_before = fs::metadata(&preset_path).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(25));
    save_preset(&preset_path, &preset).unwrap();
    let pm_after = fs::metadata(&preset_path).unwrap().modified().unwrap();
    assert_eq!(
        pm_before, pm_after,
        "identical preset must not rewrite disk"
    );

    // Out-of-bounds JSON values must be sanitized on load.
    fs::write(
        &cfg_path,
        r#"{"debounce_ms":99999,"conflict_start":0,"conflict_pad":99,"undo_max_batches":999999,"undo_retention_days":0}"#,
    )
    .unwrap();
    let loaded = AppConfig::load_from(&cfg_path);
    assert_eq!(loaded.debounce_ms, 400);
    assert_eq!(loaded.conflict_start, 1);
    assert_eq!(loaded.conflict_pad, 4);
    assert_eq!(loaded.undo_max_batches, 500);
    assert_eq!(loaded.undo_retention_days, 1);
}

#[test]
fn test_pipeline_history_in_place_undo_redo_preserves_methods_on_empty_stack() {
    let mut history = PipelineHistory::default();
    let original = vec![MethodNode::new(
        1,
        RenameMethod::Add {
            text: "keep_".into(),
            position: 0,
            backwards: false,
            apply_to: ApplyTo::Name,
        },
    )];
    let mut methods = original.clone();

    assert!(!history.undo_in_place(&mut methods));
    assert!(!history.redo_in_place(&mut methods));
    assert_eq!(methods, original);

    history.push_snapshot(&methods);
    methods.clear();
    assert!(history.undo_in_place(&mut methods));
    assert_eq!(methods, original);
    assert!(history.redo_in_place(&mut methods));
    assert_eq!(methods.len(), 0);
}

#[test]
fn test_updater_apply_verified_rejects_tampered_staged_exe_and_accepts_valid() {
    let tmp = tempdir().unwrap();
    let exe_path = tmp.path().join("BaRenamer.exe");
    let staged_path = staging_exe_path(&exe_path);
    fs::write(&exe_path, b"MZ_OLD_V1").unwrap();
    fs::write(&staged_path, b"MZ_NEW_V2").unwrap();

    let expected_sha = compute_file_sha256(&staged_path).unwrap();

    // Tamper staged binary after download -> re-verification must reject before swap.
    fs::write(&staged_path, b"MZ_TAMPERED").unwrap();
    let err = apply_verified_staged_executable(&exe_path, &staged_path, &expected_sha).unwrap_err();
    assert!(err.contains("SHA-256"));
    assert_eq!(fs::read(&exe_path).unwrap(), b"MZ_OLD_V1");

    // Restore genuine staged binary -> re-verification succeeds and swaps cleanly.
    fs::write(&staged_path, b"MZ_NEW_V2").unwrap();
    apply_verified_staged_executable(&exe_path, &staged_path, &expected_sha).unwrap();
    assert_eq!(fs::read(&exe_path).unwrap(), b"MZ_NEW_V2");
}

#[test]
fn test_metadata_cache_enforces_max_entries_fifo_eviction() {
    let mut cache = MetadataCache::with_max_entries(2);
    cache.insert(1, LazyMeta::default());
    cache.insert(2, LazyMeta::default());
    assert_eq!(cache.len(), 2);

    // Updating existing key must not evict other keys.
    cache.insert(1, LazyMeta::default());
    assert_eq!(cache.len(), 2);
    assert!(cache.get_cached(1).is_some());
    assert!(cache.get_cached(2).is_some());

    // Inserting a 3rd distinct key evicts oldest key (1).
    cache.insert(3, LazyMeta::default());
    assert_eq!(cache.len(), 2);
    assert!(cache.get_cached(1).is_none());
    assert!(cache.get_cached(2).is_some());
    assert!(cache.get_cached(3).is_some());
}

#[test]
fn test_shell_arg_path_recovers_drive_root_quote_escape() {
    assert_eq!(normalize_shell_arg_path(r#"D:""#), PathBuf::from(r"D:\"));
    assert_eq!(normalize_shell_arg_path(r"D:\."), PathBuf::from(r"D:\"));
    assert_eq!(
        normalize_shell_arg_path(r"C:\Users\Photos"),
        PathBuf::from(r"C:\Users\Photos")
    );
}

#[test]
fn test_cli_rejects_unknown_short_flag_flag_as_value_and_missing_input() {
    assert!(parse_cli_args(&["--cli".into(), "-x".into()]).is_err());
    assert!(parse_cli_args(&["--cli".into(), "--preset".into(), "--dry-run".into()]).is_err());

    let storage_root = tempdir().unwrap();
    let storage = StorageLayout::resolve(None, storage_root.path().to_path_buf(), false);
    let missing_dir = storage_root.path().join("does_not_exist_12345");
    let args = parse_cli_args(&[
        "--cli".into(),
        "--mode".into(),
        "copy".into(),
        "--target-dir".into(),
        storage_root.path().to_string_lossy().into_owned(),
        missing_dir.to_string_lossy().into_owned(),
    ])
    .unwrap();
    let err = run_headless_cli(&args, &storage).unwrap_err();
    assert!(err.contains("找不到輸入路徑"));
}

#[test]
fn test_bounded_regex_rejects_oversized_pattern_and_disk_io_cancels_immediately() {
    // 2 MiB NFA ceiling must reject massive Unicode repetition patterns.
    let huge = r"\p{L}{20000}";
    assert!(inspect_regex_match(huge, "", false, ReplaceOccurrence::All, "abc").is_err());

    // Disk-I/O tag evaluation must check cancellation on every entry (not only every 1024 entries).
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("a.bin"), b"1").unwrap();
    fs::write(tmp.path().join("b.bin"), b"2").unwrap();
    let mut dirs = DirPool::new();
    let d = dirs.intern(tmp.path());
    let entries = vec![
        FileEntry::new(0, d, "a.bin", false, 1, 0, 0),
        FileEntry::new(1, d, "b.bin", false, 1, 0, 0),
    ];
    let node = MethodNode::new(
        1,
        RenameMethod::NewName {
            pattern: "<Checksum:SHA256:8>".into(),
            apply_to: ApplyTo::Name,
        },
    );
    let compiled = CompiledPipeline::compile(&[node]).unwrap();
    let cancel_atom = AtomicU64::new(99);
    let mut cache = MetadataCache::new();
    let cancelled = compiled.evaluate_batch(&entries, &dirs, &mut cache, Some((&cancel_atom, 1)));
    assert!(cancelled.is_none());
    assert_eq!(cache.hash_disk_reads(), 0);
}
