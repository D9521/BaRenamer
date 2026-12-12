//! Integration tests for Advanced Renamer-grade features:
//! - AppConfig JSON persistence & clamping
//! - Natural numeric sorting (`img2 < img10`)
//! - Companion-file Pair Renaming (`DSC001.JPG` + `DSC001.RAW` + `DSC001.XMP`)
//! - `<Tag>` evaluation inside `Replace::replace_with`
//! - Custom conflict numbering formats & illegal-character auto-sanitization
//! - Incremental race-free scanning & system/hidden file filtering
//! - UndoStore clear_all

use barenamer::core::collision::{
    CollisionOptions, resolve_collisions_with_options, sanitize_illegal_chars,
};
use barenamer::core::config::{AppConfig, IllegalCharPolicy};
use barenamer::core::metadata::MetadataCache;
use barenamer::core::model::{
    ApplyTo, BatchMode, ConflictPolicy, DirPool, FileEntry, PreviewResult, RowStatus, natural_cmp,
};
use barenamer::core::pipeline::{CompiledPipeline, MethodNode, RenameMethod, ReplaceOccurrence};
use barenamer::core::scanner::{ScanOptions, scan_paths_incremental};
use barenamer::core::undo::UndoStore;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

#[test]
fn test_app_config_roundtrip_and_sanitized_bounds() {
    let tmp = tempdir().unwrap();
    let cfg_path = tmp.path().join("config.json");

    let cfg = AppConfig {
        window_width: 1440.0,
        window_height: 900.0,
        window_x: Some(120),
        window_y: Some(80),
        left_panel_width: 410.0,
        pair_renaming: true,
        conflict_sep: "()".to_string(),
        conflict_pad: 3,
        illegal_char_policy: IllegalCharPolicy::Replace,
        illegal_char_replacement: "-".to_string(),
        last_methods: vec![MethodNode::new(
            1,
            RenameMethod::NewName {
                pattern: "<Name>_<Inc Nr:1:1:3>".into(),
                apply_to: ApplyTo::Name,
            },
        )],
        ..Default::default()
    };

    cfg.save_to(&cfg_path).unwrap();
    let loaded = AppConfig::load_from(&cfg_path);
    assert_eq!(loaded.window_width, 1440.0);
    assert_eq!(loaded.window_height, 900.0);
    assert_eq!(loaded.window_x, Some(120));
    assert_eq!(loaded.left_panel_width, 410.0);
    assert!(loaded.pair_renaming);
    assert_eq!(loaded.conflict_sep_index(), 3);
    assert_eq!(loaded.illegal_char_policy, IllegalCharPolicy::Replace);
    assert_eq!(loaded.last_methods.len(), 1);

    // Extreme values clamp cleanly
    let extreme = AppConfig {
        window_width: 100.0,
        left_panel_width: 9999.0,
        ..Default::default()
    };
    let (w, h, left) = extreme.sanitized_dimensions();
    assert_eq!(w, 960.0);
    assert_eq!(h, 780.0);
    assert_eq!(left, 580.0);
}

#[test]
fn test_natural_sort_ordering() {
    let mut names = vec!["img10.jpg", "img2.jpg", "img1.jpg", "IMG20.jpg", "img3.jpg"];
    names.sort_by(|a, b| natural_cmp(a, b));
    assert_eq!(
        names,
        vec!["img1.jpg", "img2.jpg", "img3.jpg", "img10.jpg", "IMG20.jpg"]
    );
}

#[test]
fn test_pair_renaming_keeps_companion_files_synchronized() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Shoot"));
    let entries = vec![
        FileEntry::new(0, d, "DSC001.JPG", false, 100, 0, 0),
        FileEntry::new(1, d, "DSC001.RAW", false, 200, 0, 0),
        FileEntry::new(2, d, "DSC001.xmp", false, 50, 0, 0),
        FileEntry::new(3, d, "DSC002.JPG", false, 100, 0, 0),
        FileEntry::new(4, d, "DSC002.RAW", false, 200, 0, 0),
    ];
    let nodes = vec![MethodNode::new(
        1,
        RenameMethod::NewName {
            pattern: "Trip_<Inc Nr:1:1:3>".into(),
            apply_to: ApplyTo::Name,
        },
    )];
    let compiled = CompiledPipeline::compile(&nodes).unwrap();
    let mut cache = MetadataCache::new();

    // With pair_renaming = true, companion files share exact sequence index!
    let paired = compiled
        .evaluate_batch_with_options(&entries, &dirs, &mut cache, None, true)
        .unwrap();
    let names: Vec<&str> = paired
        .iter()
        .map(|r| r.new_name.as_deref().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "Trip_001.JPG",
            "Trip_001.RAW",
            "Trip_001.xmp",
            "Trip_002.JPG",
            "Trip_002.RAW",
        ]
    );
}

#[test]
fn test_replace_supports_tags_in_replacement_string() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Photos\Kyoto"));
    let entries = vec![
        FileEntry::new(0, d, "IMG_a.jpg", false, 10, 0, 0),
        FileEntry::new(1, d, "IMG_b.jpg", false, 10, 0, 0),
    ];
    let nodes = vec![MethodNode::new(
        1,
        RenameMethod::Replace {
            find: "IMG".into(),
            replace_with: "<DirName:1>_<Inc Nr:1:1:2>".into(),
            is_regex: false,
            case_sensitive: true,
            occurrence: ReplaceOccurrence::All,
            apply_to: ApplyTo::Name,
        },
    )];
    let compiled = CompiledPipeline::compile(&nodes).unwrap();
    let mut cache = MetadataCache::new();
    let out = compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(out[0].new_name.as_deref(), Some("Kyoto_01_a.jpg"));
    assert_eq!(out[1].new_name.as_deref(), Some("Kyoto_02_b.jpg"));
}

#[test]
fn test_custom_conflict_format_and_illegal_char_sanitization() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Music"));
    let entries = vec![
        FileEntry::new(0, d, "track1.mp3", false, 10, 0, 0),
        FileEntry::new(1, d, "track2.mp3", false, 10, 0, 0),
    ];
    let mut previews = vec![
        PreviewResult {
            new_name: Some("Song: A/B?.mp3".into()),
            status: RowStatus::Ready,
            error: Default::default(),
        },
        PreviewResult {
            new_name: Some("Song: A/B?.mp3".into()),
            status: RowStatus::Ready,
            error: Default::default(),
        },
    ];

    let opts = CollisionOptions {
        conflict_sep: "()".to_string(),
        conflict_start: 2,
        conflict_pad: 2,
        illegal_char_policy: IllegalCharPolicy::Replace,
        illegal_char_replacement: "_".to_string(),
    };

    let stats = resolve_collisions_with_options(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Rename,
        None,
        ConflictPolicy::AppendNumber,
        false,
        &opts,
    );
    assert_eq!(stats.errors, 0);
    assert_eq!(stats.conflicts, 0);
    assert_eq!(previews[0].new_name.as_deref(), Some("Song_ A_B_.mp3"));
    assert_eq!(
        previews[1].new_name.as_deref(),
        Some("Song_ A_B_ (02).mp3")
    );

    assert_eq!(
        sanitize_illegal_chars("a:b*c?.txt", IllegalCharPolicy::Remove, "").as_deref(),
        Some("abc.txt")
    );
}

#[test]
fn test_incremental_scan_and_system_junk_filter() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("photo1.jpg"), b"1").unwrap();
    fs::write(tmp.path().join("Thumbs.db"), b"junk").unwrap();
    fs::write(tmp.path().join("desktop.ini"), b"junk").unwrap();
    fs::write(tmp.path().join(".DS_Store"), b"junk").unwrap();

    let mut existing = HashSet::new();
    let opts = ScanOptions {
        recursive: true,
        extensions: Vec::new(),
        include_files: true,
        include_dirs: false,
        ignore_system_hidden: true,
    };

    let first = scan_paths_incremental(&[tmp.path().to_path_buf()], &opts, &mut existing);
    assert_eq!(first.len(), 1);
    assert_eq!(&*first[0].name, "photo1.jpg");

    // Adding a second file incrementally only returns the new file and never duplicates photo1.jpg
    fs::write(tmp.path().join("photo2.jpg"), b"2").unwrap();
    let second = scan_paths_incremental(&[tmp.path().to_path_buf()], &opts, &mut existing);
    assert_eq!(second.len(), 1);
    assert_eq!(&*second[0].name, "photo2.jpg");

    // Verify UndoStore::clear_all cleans persisted batches
    let undo_dir = tempdir().unwrap();
    let store = UndoStore::with_dir(undo_dir.path());
    store
        .record_batch(
            BatchMode::Rename,
            &[barenamer::core::executor::BatchOperation {
                src: tmp.path().join("a.txt"),
                dst: tmp.path().join("b.txt"),
                is_dir: false,
            }],
        )
        .unwrap();
    assert_eq!(store.list_batches().unwrap().len(), 1);
    store.clear_all().unwrap();
    assert!(store.list_batches().unwrap().is_empty());
}
