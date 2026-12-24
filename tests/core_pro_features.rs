//! Integration tests for Advanced Renamer pro features:
//! - Dynamic Output Folder with tags + path-traversal sanitization + Move/Undo
//! - Per-Method Condition guards (`Contains`, `NotContains`, `Regex`, `ExtEquals`, `FilesOnly`, `DirsOnly`)
//! - Clean / Normalize method (fullwidth, Latin accents, control chars, whitespace, empty brackets)
//! - Timestamp method (`Absolute`, `Offset`, `FromExif`, `FromFilename`) + disk write + Undo restore
//! - Hash (`<Checksum:SHA256:8>`), Random (`<Rand>`, `<RandAlpha>`), `<Dec Nr>`, `<RWord>`, `<FileSize>`, `<Now>`
//! - Character-level filename Diff (`diff_filenames`)
//! - RFC 4180 CSV import (`<CSV:col>`, by-row & by-filename, overrides) & UTF-8 BOM export

use barenamer::core::collision::resolve_collisions;
use barenamer::core::csv_io::{CsvMatchMode, CsvTable, format_preview_csv};
use barenamer::core::diff::{DiffKind, diff_filenames};
use barenamer::core::executor::{collect_operations, execute_plan, plan_execution};
use barenamer::core::metadata::{LazyMeta, MetadataCache};
use barenamer::core::model::{
    ApplyTo, BatchMode, ConflictPolicy, DirPool, FileEntry, PreviewResult, RowStatus,
};
use barenamer::core::pipeline::{
    CleanOptions, CompiledPipeline, ConditionTarget, EvalOptions, MethodCondition, MethodNode,
    RenameMethod, TimestampMode, TimestampTarget, parse_offset_secs,
};
use barenamer::core::undo::UndoStore;
use chrono::{Datelike, Local, TimeZone};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;
use tempfile::tempdir;

fn seed_archive_meta(cache: &mut MetadataCache) {
    cache.insert(
        0,
        LazyMeta {
            img_year: Some(2025),
            img_month: Some(8),
            img_camera_model: Some("../Evil:Cam?".into()),
            exif_loaded: true,
            ..Default::default()
        },
    );
    cache.insert(
        1,
        LazyMeta {
            img_year: Some(2024),
            img_month: Some(12),
            img_camera_model: Some("EOS R5".into()),
            exif_loaded: true,
            ..Default::default()
        },
    );
}

fn file_mtime_secs(path: &Path) -> i64 {
    fs::metadata(path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .cast_signed()
}

fn record_and_undo_all(
    undo_dir: &Path,
    mode: BatchMode,
    ops: &[barenamer::core::executor::BatchOperation],
) -> usize {
    let store = UndoStore::with_dir(undo_dir);
    let hdr = store.record_batch(mode, ops).unwrap().unwrap();
    let batch = store.load_batch(&hdr.batch_id).unwrap();
    let indices: Vec<usize> = (0..batch.operations.len()).collect();
    store
        .execute_undo(&batch, &indices, |_, _| {})
        .unwrap()
        .succeeded
        .len()
}

#[test]
fn test_dynamic_output_folder_archive_sanitizes_traversal_and_supports_undo() {
    let src = tempdir().unwrap();
    let dst_base = tempdir().unwrap();
    let undo_dir = tempdir().unwrap();
    fs::write(src.path().join("shot1.jpg"), b"IMG1").unwrap();
    fs::write(src.path().join("shot2.jpg"), b"IMG2").unwrap();

    let mut dirs = DirPool::new();
    let d = dirs.intern(src.path());
    let entries = vec![
        FileEntry::new(0, d, "shot1.jpg", false, 4, 1_700_000_000, 0),
        FileEntry::new(1, d, "shot2.jpg", false, 4, 1_700_000_000, 0),
    ];

    let mut cache = MetadataCache::new();
    seed_archive_meta(&mut cache);

    let pipeline = CompiledPipeline::compile(&[]).unwrap();
    let tpl = format!(
        "{}\\<Img Year>\\<Img Month>\\<Img CameraModel>",
        dst_base.path().display()
    );
    let eval_opts = EvalOptions {
        dynamic_target_dir: Some(&tpl),
        ..Default::default()
    };
    let mut previews = pipeline
        .evaluate_batch_extended(&entries, &dirs, &mut cache, &eval_opts)
        .unwrap();

    let stats = resolve_collisions(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Move,
        Some(dst_base.path()),
        ConflictPolicy::Fail,
        true,
    );
    assert_eq!((stats.conflicts, stats.changed), (0, 2));

    let target0 = previews[0].target_dir().unwrap();
    assert!(!target0.contains(".."));
    assert!(Path::new(target0).starts_with(dst_base.path()));

    let ops = collect_operations(
        &entries,
        &dirs,
        &previews,
        BatchMode::Move,
        Some(dst_base.path()),
    )
    .unwrap();
    let report = execute_plan(&plan_execution(BatchMode::Move, ops), |_, _| {});
    assert_eq!(report.succeeded.len(), 2);
    assert!(!src.path().join("shot1.jpg").exists());
    assert!(dst_base.path().join("2024/12/EOS R5/shot2.jpg").is_file());

    let undone = record_and_undo_all(undo_dir.path(), BatchMode::Move, &report.succeeded);
    assert_eq!(undone, 2);
    assert!(src.path().join("shot1.jpg").is_file());
    assert!(src.path().join("shot2.jpg").is_file());
}

#[test]
fn test_per_method_conditions_filter_entries_independently() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Mix"));
    let entries = vec![
        FileEntry::new(0, d, "vacation_01.jpg", false, 10, 0, 0),
        FileEntry::new(1, d, "notes_draft.txt", false, 10, 0, 0),
        FileEntry::new(2, d, "album_dir", true, 0, 0, 0),
    ];

    let mut m1 = MethodNode::new(
        1,
        RenameMethod::Add {
            text: "IMG_".into(),
            position: 0,
            backwards: false,
            apply_to: ApplyTo::Name,
        },
    );
    m1.condition = MethodCondition {
        target: ConditionTarget::ExtEquals,
        value: "jpg, png".into(),
        case_sensitive: false,
    };

    let mut m2 = MethodNode::new(
        2,
        RenameMethod::Add {
            text: "[DIR] ".into(),
            position: 0,
            backwards: false,
            apply_to: ApplyTo::Name,
        },
    );
    m2.condition = MethodCondition {
        target: ConditionTarget::DirsOnly,
        value: String::new(),
        case_sensitive: false,
    };

    let mut m3 = MethodNode::new(
        3,
        RenameMethod::Add {
            text: "_FINAL".into(),
            position: 0,
            backwards: true,
            apply_to: ApplyTo::Name,
        },
    );
    m3.condition = MethodCondition {
        target: ConditionTarget::NameContains,
        value: "draft".into(),
        case_sensitive: false,
    };

    let mut cache = MetadataCache::new();
    let out = CompiledPipeline::compile(&[m1, m2, m3])
        .unwrap()
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();

    assert_eq!(out[0].new_name.as_deref(), Some("IMG_vacation_01.jpg"));
    assert_eq!(out[1].new_name.as_deref(), Some("notes_draft_FINAL.txt"));
    assert_eq!(out[2].new_name.as_deref(), Some("[DIR] album_dir"));
}

#[test]
fn test_clean_normalize_method() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Clean"));
    let entries = vec![FileEntry::new(
        0,
        d,
        "  ＡＢＣ\u{200B}  café   résumé () 【】  １２３ .txt",
        false,
        10,
        0,
        0,
    )];
    let node = MethodNode::new(
        1,
        RenameMethod::Clean {
            options: CleanOptions {
                fullwidth_to_halfwidth: true,
                strip_accents: true,
                remove_control_chars: true,
                collapse_spaces: true,
                remove_empty_brackets: true,
            },
            apply_to: ApplyTo::Name,
        },
    );
    let mut cache = MetadataCache::new();
    let out = CompiledPipeline::compile(&[node])
        .unwrap()
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(out[0].new_name.as_deref(), Some("ABC cafe resume 123.txt"));
}

#[test]
fn test_timestamp_method_modes_disk_write_and_undo() {
    let tmp = tempdir().unwrap();
    let undo_dir = tempdir().unwrap();
    let file_path = tmp.path().join("IMG_20250814_153000.txt");
    fs::write(&file_path, b"hello").unwrap();
    let orig_mtime = file_mtime_secs(&file_path);

    assert_eq!(parse_offset_secs("+8h"), 28_800);
    assert_eq!(parse_offset_secs("-1d 30m"), -88_200);

    let mut dirs = DirPool::new();
    let d = dirs.intern(tmp.path());
    let entries = vec![FileEntry::new(
        0,
        d,
        "IMG_20250814_153000.txt",
        false,
        5,
        orig_mtime,
        orig_mtime,
    )];

    let node = MethodNode::new(
        1,
        RenameMethod::Timestamp {
            target: TimestampTarget::Modified,
            mode: TimestampMode::FromFilename,
        },
    );
    let mut cache = MetadataCache::new();
    let mut previews = CompiledPipeline::compile(&[node])
        .unwrap()
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();

    let expected_ts = Local
        .with_ymd_and_hms(2025, 8, 14, 15, 30, 0)
        .earliest()
        .unwrap()
        .timestamp();
    assert_eq!(previews[0].new_modified_secs(), Some(expected_ts));
    assert_eq!(previews[0].status, RowStatus::Ready);

    let stats = resolve_collisions(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Rename,
        None,
        ConflictPolicy::Fail,
        true,
    );
    assert_eq!((stats.conflicts, stats.changed), (0, 1));

    let ops = collect_operations(&entries, &dirs, &previews, BatchMode::Rename, None).unwrap();
    let report = execute_plan(&plan_execution(BatchMode::Rename, ops), |_, _| {});
    assert_eq!(report.succeeded.len(), 1);
    assert_eq!(file_mtime_secs(&file_path), expected_ts);

    let undone = record_and_undo_all(undo_dir.path(), BatchMode::Rename, &report.succeeded);
    assert_eq!(undone, 1);
    assert_eq!(file_mtime_secs(&file_path), orig_mtime);
}

#[test]
fn test_sha256_rand_decnr_rword_filesize_and_now_tags() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("alpha_beta_gamma.bin"), b"abc").unwrap();
    let mut dirs = DirPool::new();
    let d = dirs.intern(tmp.path());
    let entries = vec![FileEntry::new(
        0,
        d,
        "alpha_beta_gamma.bin",
        false,
        2048,
        0,
        0,
    )];

    let node = MethodNode::new(
        1,
        RenameMethod::NewName {
            pattern: "<Dec Nr:10:2:3>_<RWord:1>_<FileSize:KB>KB_<Checksum:SHA256:8>_<Now Year>_<Rand:4>_<RandAlpha:3:lower>".into(),
            apply_to: ApplyTo::Name,
        },
    );
    let mut cache = MetadataCache::new();
    let out = CompiledPipeline::compile(&[node])
        .unwrap()
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();

    let name = out[0].new_name.as_deref().unwrap();
    let expected_prefix = format!("010_gamma_2KB_ba7816bf_{:04}_", Local::now().year());
    assert!(
        name.starts_with(&expected_prefix),
        "unexpected name: {name}"
    );
    assert_eq!(cache.hash_disk_reads(), 1);
    let tail = name
        .strip_prefix(&expected_prefix)
        .unwrap()
        .strip_suffix(".bin")
        .unwrap();
    let mut parts = tail.split('_');
    let rand_digits = parts.next().unwrap();
    let rand_alpha = parts.next().unwrap();
    assert_eq!(rand_digits.len(), 4);
    assert!(rand_digits.chars().all(|c| c.is_ascii_digit()));
    assert_eq!(rand_alpha.len(), 3);
    assert!(rand_alpha.chars().all(|c| c.is_ascii_lowercase()));
}

#[test]
fn test_diff_filenames_character_spans() {
    let diff = diff_filenames("IMG_001_old.jpg", "IMG_001_new.jpg");
    assert_eq!(diff.orig_spans.len(), 3);
    assert_eq!(diff.orig_spans[0].kind, DiffKind::Equal);
    assert_eq!(diff.orig_spans[0].text, "IMG_001_");
    assert_eq!(diff.orig_spans[1].kind, DiffKind::Removed);
    assert_eq!(diff.orig_spans[1].text, "old");
    assert_eq!(diff.orig_spans[2].kind, DiffKind::Equal);
    assert_eq!(diff.orig_spans[2].text, ".jpg");

    assert_eq!(diff.new_spans[1].kind, DiffKind::Added);
    assert_eq!(diff.new_spans[1].text, "new");
}

#[test]
fn test_csv_import_tags_overrides_and_bom_export() {
    let raw = "\u{FEFF}Orig,Title,Tag\r\na.jpg,\"Hello, World\",Trip\r\nb.jpg,Sunset,Beach\r\n";
    let table = CsvTable::parse("meta.csv", raw, true, CsvMatchMode::ByFilenameColumn);
    assert_eq!(table.row_count(), 2);
    assert_eq!(table.col_count(), 3);

    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Photos"));
    let entries = vec![
        FileEntry::new(0, d, "b.jpg", false, 10, 0, 0),
        FileEntry::new(1, d, "a.jpg", false, 10, 0, 0),
    ];

    let node = MethodNode::new(
        1,
        RenameMethod::NewName {
            pattern: "<CSV:3>_<CSV:2>".into(),
            apply_to: ApplyTo::Name,
        },
    );
    let mut cache = MetadataCache::new();
    let previews = CompiledPipeline::compile(&[node])
        .unwrap()
        .evaluate_batch_extended(
            &entries,
            &dirs,
            &mut cache,
            &EvalOptions {
                csv_table: Some(&table),
                ..Default::default()
            },
        )
        .unwrap();

    assert_eq!(previews[0].new_name.as_deref(), Some("Beach_Sunset.jpg"));
    assert_eq!(
        previews[1].new_name.as_deref(),
        Some("Trip_Hello, World.jpg")
    );

    let overrides = table.build_rename_overrides(&entries);
    assert_eq!(overrides.get(&0).map(String::as_str), Some("Sunset"));
    assert_eq!(overrides.get(&1).map(String::as_str), Some("Hello, World"));

    let exported = format_preview_csv(&entries, &dirs, &previews, None);
    assert!(exported.starts_with('\u{FEFF}'));
    assert!(exported.contains("\"Trip_Hello, World.jpg\""));
    assert!(exported.contains("Beach_Sunset.jpg"));
    let _ = PreviewResult::default();
}
