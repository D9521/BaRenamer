//! Integration tests for batch condition checking, reverse/shuffle ordering,
//! cooperative mid-batch cancellation, pipeline Undo/Redo history, and Headless CLI (`--cli`).

use barenamer::core::cli::{parse_cli_args, run_headless_cli};
use barenamer::core::config::StorageLayout;
use barenamer::core::executor::{BatchOperation, execute_plan_cancellable, plan_execution};
use barenamer::core::list_ops::{
    PatternMatchMode, batch_check_by_pattern, entry_in_path_keys, normalize_path_keys,
    reverse_order, shuffle_order,
};
use barenamer::core::model::{ApplyTo, BatchMode, DirPool, FileEntry, PreviewResult};
use barenamer::core::pipeline::{MethodNode, PipelineHistory, RenameMethod};
use barenamer::core::preset::{PresetFile, save_named_preset, save_preset};
use barenamer::core::undo::UndoStore;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::tempdir;

#[test]
fn test_batch_check_by_pattern_plain_wildcard_regex_and_error() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Items"));
    let mut entries = vec![
        FileEntry::new(0, d, "IMG_001.jpg", false, 10, 0, 0),
        FileEntry::new(1, d, "IMG_002.png", false, 10, 0, 0),
        FileEntry::new(2, d, "draft_notes.txt", false, 10, 0, 0),
    ];

    // Disable all *.jpg via wildcard
    let m1 = batch_check_by_pattern(
        &mut entries,
        "*.jpg",
        PatternMatchMode::Wildcard,
        false,
        false,
    )
    .unwrap();
    assert_eq!(m1, 1);
    assert!(!entries[0].is_enabled());
    assert!(entries[1].is_enabled());

    // Disable all IMG_\d+ via regex
    let m2 = batch_check_by_pattern(
        &mut entries,
        r"^IMG_\d+",
        PatternMatchMode::Regex,
        true,
        false,
    )
    .unwrap();
    assert_eq!(m2, 2);
    assert!(!entries[1].is_enabled());
    assert!(entries[2].is_enabled());

    // Re-enable plain substring "002"
    let m3 =
        batch_check_by_pattern(&mut entries, "002", PatternMatchMode::Plain, false, true).unwrap();
    assert_eq!(m3, 1);
    assert!(entries[1].is_enabled());

    // Invalid regex returns friendly error without mutating entries
    assert!(
        batch_check_by_pattern(
            &mut entries,
            "[unclosed",
            PatternMatchMode::Regex,
            false,
            false
        )
        .is_err()
    );
}

#[test]
fn test_reverse_shuffle_and_failed_path_keys() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Order"));
    let mut entries: Vec<FileEntry> = (0u32..8)
        .map(|i| FileEntry::new(i, d, format!("f{i}.txt"), false, 1, 0, 0))
        .collect();
    let mut previews: Vec<PreviewResult> = (0..8)
        .map(|i| PreviewResult {
            new_name: Some(format!("new_{i}.txt").into()),
            ..PreviewResult::default()
        })
        .collect();

    reverse_order(&mut entries, &mut previews);
    assert_eq!(&*entries[0].name, "f7.txt");
    assert_eq!(previews[0].new_name.as_deref(), Some("new_7.txt"));
    assert_eq!(&*entries[7].name, "f0.txt");

    let before_shuffle: Vec<u32> = entries.iter().map(|e| e.id).collect();
    shuffle_order(&mut entries, &mut previews, 0x1234_5678_9ABC_DEF0);
    let after_shuffle: Vec<u32> = entries.iter().map(|e| e.id).collect();
    assert_ne!(before_shuffle, after_shuffle);
    // Lockstep invariant: preview index still matches its entry's original ID
    for (e, p) in entries.iter().zip(previews.iter()) {
        let expected = format!("new_{}.txt", e.id);
        assert_eq!(p.new_name.as_deref(), Some(expected.as_str()));
    }

    let failed_path = Path::new(r"C:\Order\f3.txt");
    let keys = normalize_path_keys([failed_path]);
    let kept: Vec<&str> = entries
        .iter()
        .filter(|e| entry_in_path_keys(e, &dirs, &keys))
        .map(|e| &*e.name)
        .collect();
    assert_eq!(kept, vec!["f3.txt"]);
}

#[test]
fn test_cancellable_execution_stops_cleanly_and_preserves_atomic_cycles() {
    let tmp = tempdir().unwrap();
    for i in 0..5 {
        fs::write(tmp.path().join(format!("src_{i}.txt")), b"data").unwrap();
    }
    let ops: Vec<BatchOperation> = (0..5)
        .map(|i| {
            BatchOperation::new(
                tmp.path().join(format!("src_{i}.txt")),
                tmp.path().join(format!("dst_{i}.txt")),
                false,
            )
        })
        .collect();

    let cancel = AtomicBool::new(false);
    let plan = plan_execution(BatchMode::Rename, ops);
    let report = execute_plan_cancellable(&plan, Some(&cancel), |done, _| {
        if done == 2 {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert!(report.cancelled);
    assert_eq!(report.succeeded.len(), 2);
    assert!(tmp.path().join("dst_0.txt").is_file());
    assert!(tmp.path().join("dst_1.txt").is_file());
    assert!(tmp.path().join("src_2.txt").is_file());

    // Atomic cycle guarantee: cancelling during Phase 1A still completes Phase 2 (no temp stranded)
    let cyc_dir = tempdir().unwrap();
    fs::write(cyc_dir.path().join("a.txt"), b"A").unwrap();
    fs::write(cyc_dir.path().join("b.txt"), b"B").unwrap();
    let cyc_ops = vec![
        BatchOperation::new(
            cyc_dir.path().join("a.txt"),
            cyc_dir.path().join("b.txt"),
            false,
        ),
        BatchOperation::new(
            cyc_dir.path().join("b.txt"),
            cyc_dir.path().join("a.txt"),
            false,
        ),
    ];
    let cyc_cancel = AtomicBool::new(false);
    let cyc_plan = plan_execution(BatchMode::Rename, cyc_ops);
    assert!(cyc_plan.used_two_phase);
    let cyc_rep = execute_plan_cancellable(&cyc_plan, Some(&cyc_cancel), |done, _| {
        if done == 1 {
            cyc_cancel.store(true, Ordering::Relaxed);
        }
    });
    assert!(!cyc_rep.cancelled);
    assert_eq!(cyc_rep.succeeded.len(), 2);
    assert_eq!(fs::read(cyc_dir.path().join("a.txt")).unwrap(), b"B");
    assert_eq!(fs::read(cyc_dir.path().join("b.txt")).unwrap(), b"A");
}

#[test]
fn test_pipeline_history_undo_redo_dedup_and_depth_cap() {
    let mut history = PipelineHistory::with_max_depth(3);
    assert!(!history.can_undo());
    assert!(!history.can_redo());

    let n1 = vec![MethodNode::new(
        1,
        RenameMethod::NewName {
            pattern: "A".into(),
            apply_to: ApplyTo::Name,
        },
    )];
    let n2 = vec![MethodNode::new(
        1,
        RenameMethod::NewName {
            pattern: "B".into(),
            apply_to: ApplyTo::Name,
        },
    )];
    let n3 = vec![MethodNode::new(
        1,
        RenameMethod::NewName {
            pattern: "C".into(),
            apply_to: ApplyTo::Name,
        },
    )];
    let n4 = vec![MethodNode::new(
        1,
        RenameMethod::NewName {
            pattern: "D".into(),
            apply_to: ApplyTo::Name,
        },
    )];

    history.push_snapshot(&[]);
    history.push_snapshot(&[]); // duplicate ignored
    assert_eq!(history.undo_len(), 1);

    history.push_snapshot(&n1);
    history.push_snapshot(&n2);
    history.push_snapshot(&n3); // exceeds cap 3, drops oldest `[]`
    assert_eq!(history.undo_len(), 3);

    let back1 = history.undo(n4.clone()).unwrap();
    assert_eq!(back1, n3);
    assert!(history.can_redo());

    let fwd1 = history.redo(back1).unwrap();
    assert_eq!(fwd1, n4);
    assert!(!history.can_redo());

    // Pushing a new snapshot clears redo stack
    let back2 = history.undo(fwd1).unwrap();
    assert!(history.can_redo());
    history.push_snapshot(&back2);
    assert!(!history.can_redo());
}

#[test]
fn test_headless_cli_dry_run_execute_named_preset_and_csv() {
    let work = tempdir().unwrap();
    let storage_root = tempdir().unwrap();
    let storage = StorageLayout::resolve(None, storage_root.path().to_path_buf(), false);

    fs::write(work.path().join("a.txt"), b"1").unwrap();
    fs::write(work.path().join("b.txt"), b"2").unwrap();
    let csv_file = work.path().join("names.csv");
    fs::write(&csv_file, "Orig,Label\na.txt,Alpha\nb.txt,Beta\n").unwrap();

    let methods = vec![MethodNode::new(
        1,
        RenameMethod::NewName {
            pattern: "<CSV:2>_<Inc Nr:1:1:2>".into(),
            apply_to: ApplyTo::Name,
        },
    )];
    let preset_path = work.path().join("rule.json");
    save_preset(&preset_path, &PresetFile::new("CLI Test", methods.clone())).unwrap();
    save_named_preset(&storage.presets_dir(), "MyRule", methods).unwrap();

    // 1. Dry-run with JSON file preset does not touch disk
    let dry_args = parse_cli_args(&[
        "--cli".into(),
        "--preset".into(),
        preset_path.to_string_lossy().into_owned(),
        "--csv".into(),
        csv_file.to_string_lossy().into_owned(),
        "--csv-by-name".into(),
        "--ext".into(),
        "txt".into(),
        "--dry-run".into(),
        work.path().to_string_lossy().into_owned(),
    ])
    .unwrap();
    let dry_sum = run_headless_cli(&dry_args, &storage).unwrap();
    assert!(dry_sum.dry_run);
    assert_eq!(dry_sum.changed, 2);
    assert!(work.path().join("a.txt").is_file());

    // 2. Real run using named preset from library renames files and records Undo journal
    let real_args = parse_cli_args(&[
        "--cli".into(),
        "--preset".into(),
        "MyRule".into(),
        "--csv".into(),
        csv_file.to_string_lossy().into_owned(),
        "--csv-by-name".into(),
        "--ext".into(),
        "txt".into(),
        work.path().to_string_lossy().into_owned(),
    ])
    .unwrap();
    let real_sum = run_headless_cli(&real_args, &storage).unwrap();
    assert_eq!((real_sum.succeeded, real_sum.failed), (2, 0));
    assert!(work.path().join("Alpha_01.txt").is_file());
    assert!(work.path().join("Beta_02.txt").is_file());
    assert_eq!(
        UndoStore::with_dir(storage.undo_dir())
            .list_batches()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn test_headless_cli_help_and_error_validation() {
    let storage_root = tempdir().unwrap();
    let storage = StorageLayout::resolve(None, storage_root.path().to_path_buf(), false);

    let help = parse_cli_args(&["--cli".into(), "--help".into()]).unwrap();
    let sum = run_headless_cli(&help, &storage).unwrap();
    assert!(sum.output_lines[0].contains("--preset"));

    assert!(parse_cli_args(&["--cli".into(), "--unknown".into()]).is_err());
    assert!(parse_cli_args(&["--cli".into(), "--mode".into(), "invalid".into()]).is_err());
    let no_input = parse_cli_args(&["--cli".into()]).unwrap();
    assert!(run_headless_cli(&no_input, &storage).is_err());
}
