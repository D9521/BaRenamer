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
use barenamer::core::config::{
    AppConfig, IllegalCharPolicy, PORTABLE_DATA_DIR_NAME, PORTABLE_MARKER_ALT_FILE,
    PORTABLE_MARKER_FILE, StorageLayout, StorageMode,
};
use barenamer::core::metadata::MetadataCache;
use barenamer::core::model::{
    ApplyTo, BatchMode, ConflictPolicy, DirPool, FileEntry, PreviewResult, RowStatus, natural_cmp,
};
use barenamer::core::pipeline::{
    CompiledPipeline, MethodNode, RenameMethod, ReplaceOccurrence, ReplacePair,
};
use barenamer::core::preset::{delete_saved_preset, list_saved_presets, save_named_preset};
use barenamer::core::regex_tools::inspect_regex_match;
use barenamer::core::scanner::{ScanOptions, scan_paths_incremental};
use barenamer::core::undo::UndoStore;
use barenamer::core::updater::{
    SemVer, UpdateCheckResult, apply_staged_executable, backup_exe_path, cleanup_update_artifacts,
    compute_file_sha256, parse_github_release_json, parse_sha256_for_asset, staging_exe_path,
    validate_https_github_url,
};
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
            is_wildcard: false,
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

#[test]
fn test_portable_storage_detection_triggers() {
    let exe_tmp = tempdir().unwrap();
    let std_tmp = tempdir().unwrap();

    // 1. Clean exe dir without marker -> Standard mode
    let standard = StorageLayout::resolve(
        Some(exe_tmp.path().to_path_buf()),
        std_tmp.path().to_path_buf(),
        false,
    );
    assert_eq!(standard.mode(), StorageMode::Standard);
    assert!(!standard.is_portable());
    assert!(!standard.is_forced_by_cli());
    assert_eq!(standard.config_path(), std_tmp.path().join("config.json"));
    assert_eq!(standard.undo_dir(), std_tmp.path().join("undo"));

    // 2. CLI --portable flag forces Portable mode without creating marker
    let cli_portable = StorageLayout::resolve(
        Some(exe_tmp.path().to_path_buf()),
        std_tmp.path().to_path_buf(),
        true,
    );
    assert_eq!(cli_portable.mode(), StorageMode::Portable);
    assert!(cli_portable.is_portable());
    assert!(cli_portable.is_forced_by_cli());
    assert_eq!(
        cli_portable.config_path(),
        exe_tmp.path().join(PORTABLE_DATA_DIR_NAME).join("config.json")
    );
    assert_eq!(
        cli_portable.undo_dir(),
        exe_tmp.path().join(PORTABLE_DATA_DIR_NAME).join("undo")
    );

    // 3. `portable.flag` marker triggers Portable mode
    let alt_marker = exe_tmp.path().join(PORTABLE_MARKER_ALT_FILE);
    fs::write(&alt_marker, "").unwrap();
    let from_alt = StorageLayout::resolve(
        Some(exe_tmp.path().to_path_buf()),
        std_tmp.path().to_path_buf(),
        false,
    );
    assert!(from_alt.is_portable());
    fs::remove_file(&alt_marker).unwrap();

    // 4. Existing `data/config.json` triggers Portable mode even without marker file
    let data_dir = exe_tmp.path().join(PORTABLE_DATA_DIR_NAME);
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(data_dir.join("config.json"), "{}").unwrap();
    let from_data_cfg = StorageLayout::resolve(
        Some(exe_tmp.path().to_path_buf()),
        std_tmp.path().to_path_buf(),
        false,
    );
    assert!(from_data_cfg.is_portable());
}

#[test]
fn test_portable_mode_switch_roundtrip_and_undo_migration() {
    let exe_tmp = tempdir().unwrap();
    let std_tmp = tempdir().unwrap();

    let cfg = AppConfig {
        pair_renaming: true,
        window_width: 1360.0,
        ..Default::default()
    };

    // Seed Standard mode with one undo batch
    let initial = StorageLayout::resolve(
        Some(exe_tmp.path().to_path_buf()),
        std_tmp.path().to_path_buf(),
        false,
    );
    assert_eq!(initial.mode(), StorageMode::Standard);
    let std_undo = UndoStore::with_dir(initial.undo_dir());
    std_undo
        .record_batch(
            BatchMode::Rename,
            &[barenamer::core::executor::BatchOperation {
                src: exe_tmp.path().join("old.txt"),
                dst: exe_tmp.path().join("new.txt"),
                is_dir: false,
            }],
        )
        .unwrap();

    // Switch Standard -> Portable
    let portable = initial.switch_mode(StorageMode::Portable, &cfg).unwrap();
    assert!(portable.is_portable());
    assert!(exe_tmp.path().join(PORTABLE_MARKER_FILE).is_file());
    assert!(portable.config_path().is_file());
    let loaded_portable = AppConfig::load_from(&portable.config_path());
    assert!(loaded_portable.pair_renaming);
    assert_eq!(loaded_portable.window_width, 1360.0);

    // Undo batch was migrated into `<exe_dir>/data/undo`
    let portable_undo = UndoStore::with_dir(portable.undo_dir());
    assert_eq!(portable_undo.list_batches().unwrap().len(), 1);

    // Next fresh launch auto-detects Portable mode
    let relaunched = StorageLayout::resolve(
        Some(exe_tmp.path().to_path_buf()),
        std_tmp.path().to_path_buf(),
        false,
    );
    assert_eq!(relaunched.mode(), StorageMode::Portable);

    // Record a second batch while in Portable mode
    portable_undo
        .record_batch(
            BatchMode::Rename,
            &[barenamer::core::executor::BatchOperation {
                src: exe_tmp.path().join("p1.txt"),
                dst: exe_tmp.path().join("p2.txt"),
                is_dir: false,
            }],
        )
        .unwrap();
    assert_eq!(portable_undo.list_batches().unwrap().len(), 2);

    // Switch Portable -> Standard
    let back_to_std = portable.switch_mode(StorageMode::Standard, &cfg).unwrap();
    assert_eq!(back_to_std.mode(), StorageMode::Standard);
    assert!(!exe_tmp.path().join(PORTABLE_MARKER_FILE).exists());
    assert!(!exe_tmp
        .path()
        .join(PORTABLE_DATA_DIR_NAME)
        .join("config.json")
        .exists());
    assert!(back_to_std.config_path().is_file());
    // Both undo batches now exist in Standard undo dir
    let std_undo_after = UndoStore::with_dir(back_to_std.undo_dir());
    assert_eq!(std_undo_after.list_batches().unwrap().len(), 2);

    // Next fresh launch auto-detects Standard mode
    let relaunched_std = StorageLayout::resolve(
        Some(exe_tmp.path().to_path_buf()),
        std_tmp.path().to_path_buf(),
        false,
    );
    assert_eq!(relaunched_std.mode(), StorageMode::Standard);
}

#[test]
fn test_enhanced_regex_backreferences_case_modifiers_and_inspector() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Media"));
    let entries = vec![
        FileEntry::new(0, d, "artist_one - song_name.mp3", false, 10, 0, 0),
        FileEntry::new(1, d, "img-0042_edit.jpg", false, 10, 0, 0),
    ];

    // 1. Classic \1 / \2 backreferences + inline ${1:title} / ${2:upper} case transforms
    let nodes = vec![MethodNode::new(
        1,
        RenameMethod::Replace {
            find: r"^(.+?)\s*-\s*(.+)$".into(),
            replace_with: r"${2:title} [\1]".into(),
            is_regex: true,
            is_wildcard: false,
            case_sensitive: false,
            occurrence: ReplaceOccurrence::All,
            apply_to: ApplyTo::Name,
        },
    )];
    let compiled = CompiledPipeline::compile(&nodes).unwrap();
    let mut cache = MetadataCache::new();
    let out = compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(
        out[0].new_name.as_deref(),
        Some("Song_Name [artist_one].mp3")
    );

    // 2. Named capture group + :upper transform + live RegexMatchInspection
    let insp = inspect_regex_match(
        r"^(?P<prefix>[a-z]+)-(\d+)_.*$",
        "${prefix:upper}_$2",
        false,
        ReplaceOccurrence::All,
        "img-0042_edit",
    )
    .unwrap();
    assert!(insp.matched);
    assert_eq!(insp.match_count, 1);
    assert_eq!(insp.result_preview, "IMG_0042");
    assert_eq!(insp.captures.len(), 3);
    assert!(insp.captures[1].token.contains("prefix"));
    assert_eq!(insp.captures[1].value, "img");
    assert_eq!(insp.captures[2].value, "0042");

    // 3. Invalid regex produces clean single-line Traditional Chinese error
    let err_msg = inspect_regex_match("([unclosed", "$1", false, ReplaceOccurrence::All, "abc")
        .unwrap_err();
    assert!(err_msg.starts_with("正則語法錯誤："));
    assert!(!err_msg.contains('\n'));

    // 4. ListReplace supports <Tag> and \1 regex backreferences
    let list_nodes = vec![MethodNode::new(
        2,
        RenameMethod::ListReplace {
            pairs: vec![ReplacePair {
                find: r"^([a-z]+)-(\d+).*".into(),
                replace_with: r"\1_<Inc Nr:1:1:2>_\2".into(),
            }],
            case_sensitive: false,
            is_regex: true,
            apply_to: ApplyTo::Name,
        },
    )];
    let list_compiled = CompiledPipeline::compile(&list_nodes).unwrap();
    let list_out = list_compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(list_out[1].new_name.as_deref(), Some("img_02_0042.jpg"));
}

#[test]
fn test_name_list_method_and_manual_overrides() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Anime"));
    let entries = vec![
        FileEntry::new(10, d, "ep1.mkv", false, 100, 0, 0),
        FileEntry::new(20, d, "ep2.mkv", false, 100, 0, 0),
        FileEntry::new(30, d, "ep3.mkv", false, 100, 0, 0),
    ];

    let nodes = vec![MethodNode::new(
        1,
        RenameMethod::NameList {
            lines: vec!["第01集 開端".into(), "".into(), "第03集 重逢".into()],
            apply_to: ApplyTo::Name,
        },
    )];
    let compiled = CompiledPipeline::compile(&nodes).unwrap();
    let mut cache = MetadataCache::new();

    let mut overrides = std::collections::HashMap::new();
    overrides.insert(20u32, "特別篇_手動微調.mkv".to_string());

    let out = compiled
        .evaluate_batch_full(&entries, &dirs, &mut cache, None, false, Some(&overrides))
        .unwrap();
    assert_eq!(out[0].new_name.as_deref(), Some("第01集 開端.mkv"));
    assert_eq!(out[1].new_name.as_deref(), Some("特別篇_手動微調.mkv"));
    assert_eq!(out[2].new_name.as_deref(), Some("第03集 重逢.mkv"));
}

#[test]
fn test_named_preset_library_crud_and_portable_migration() {
    let exe_tmp = tempdir().unwrap();
    let std_tmp = tempdir().unwrap();

    let layout = StorageLayout::resolve(
        Some(exe_tmp.path().to_path_buf()),
        std_tmp.path().to_path_buf(),
        false,
    );
    let methods = vec![MethodNode::new(
        1,
        RenameMethod::NewName {
            pattern: "Trip_<Inc Nr:1:1:3>".into(),
            apply_to: ApplyTo::Name,
        },
    )];

    let saved_path = save_named_preset(&layout.presets_dir(), "旅遊/整理:預設", methods).unwrap();
    assert!(saved_path.is_file());

    let listed = list_saved_presets(&layout.presets_dir());
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "旅遊/整理:預設");
    assert_eq!(listed[0].method_count, 1);

    // Switching Standard -> Portable automatically migrates presets too!
    let portable = layout
        .switch_mode(StorageMode::Portable, &AppConfig::default())
        .unwrap();
    let portable_presets = list_saved_presets(&portable.presets_dir());
    assert_eq!(portable_presets.len(), 1);
    assert_eq!(portable_presets[0].name, "旅遊/整理:預設");

    // Delete saved preset cleanly
    delete_saved_preset(&portable.presets_dir(), &portable_presets[0].path).unwrap();
    assert!(list_saved_presets(&portable.presets_dir()).is_empty());
}

#[test]
fn test_wildcard_mode_dot_star_no_double_replace_and_ext_leading_dot() {
    let mut dirs = DirPool::new();
    let d = dirs.intern(Path::new(r"C:\Archives"));
    let entries = vec![
        FileEntry::new(0, d, "pack1.rar", false, 10, 0, 0),
        FileEntry::new(1, d, "pack2.7z", false, 10, 0, 0),
    ];
    let mut cache = MetadataCache::new();

    // 1. Wildcard `*` -> `.zip` on Extension: works cleanly, strips leading dot, never outputs `zipzip` or `..zip`!
    let wc_nodes = vec![MethodNode::new(
        1,
        RenameMethod::Replace {
            find: "*".into(),
            replace_with: ".zip".into(),
            is_regex: false,
            is_wildcard: true,
            case_sensitive: false,
            occurrence: ReplaceOccurrence::All,
            apply_to: ApplyTo::Extension,
        },
    )];
    let wc_compiled = CompiledPipeline::compile(&wc_nodes).unwrap();
    let wc_out = wc_compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(wc_out[0].new_name.as_deref(), Some("pack1.zip"));
    assert_eq!(wc_out[1].new_name.as_deref(), Some("pack2.zip"));

    // 2. Regex `.*` -> `zip` on ReplaceOccurrence::All produces `zip` (NOT `zipzip`!)
    let re_nodes = vec![MethodNode::new(
        2,
        RenameMethod::Replace {
            find: ".*".into(),
            replace_with: "zip".into(),
            is_regex: true,
            is_wildcard: false,
            case_sensitive: false,
            occurrence: ReplaceOccurrence::All,
            apply_to: ApplyTo::Extension,
        },
    )];
    let re_compiled = CompiledPipeline::compile(&re_nodes).unwrap();
    let re_out = re_compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(re_out[0].new_name.as_deref(), Some("pack1.zip"));
    assert_eq!(re_out[1].new_name.as_deref(), Some("pack2.zip"));

    // 3. Bare `*` in Regex gives a helpful Traditional Chinese tip mentioning Wildcard / `.+`
    let bad_err = inspect_regex_match("*", "zip", false, ReplaceOccurrence::All, "rar")
        .unwrap_err();
    assert!(bad_err.contains("萬用字元"));
    assert!(bad_err.contains(".+"));

    // 4. Wildcard `?` single-char match in RemovePattern
    let q_entries = vec![FileEntry::new(0, d, "IMG_001_final.jpg", false, 10, 0, 0)];
    let q_nodes = vec![MethodNode::new(
        3,
        RenameMethod::RemovePattern {
            pattern: "IMG_???_".into(),
            is_regex: false,
            is_wildcard: true,
            case_sensitive: false,
            apply_to: ApplyTo::Name,
        },
    )];
    let q_out = CompiledPipeline::compile(&q_nodes)
        .unwrap()
        .evaluate_batch(&q_entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(q_out[0].new_name.as_deref(), Some("final.jpg"));
}

#[test]
fn test_updater_semver_json_sha256_url_guard_and_atomic_swap() {
    // 1. SemVer parsing & ordering
    assert!(SemVer::parse("v0.3.0").unwrap() < SemVer::parse("v0.4.0").unwrap());
    assert!(SemVer::parse("0.3.0").unwrap() < SemVer::parse("0.3.1").unwrap());
    assert_eq!(SemVer::parse("v0.3.0"), SemVer::parse("0.3.0"));
    assert!(SemVer::parse("not-a-version").is_none());

    // 2. HTTPS & GitHub host allowlist
    assert!(validate_https_github_url("https://github.com/D9521/BaRenamer/releases/download/v0.4.0/BaRenamer.exe").is_ok());
    assert!(validate_https_github_url("http://github.com/D9521/BaRenamer/releases").is_err());
    assert!(validate_https_github_url("https://evil.example.com/BaRenamer.exe").is_err());

    // 3. GitHub Releases JSON parsing
    let sample_json = r#"{
        "tag_name": "v0.4.0",
        "html_url": "https://github.com/D9521/BaRenamer/releases/tag/v0.4.0",
        "body": "新增自動更新功能",
        "draft": false,
        "prerelease": false,
        "assets": [
            {
                "name": "BaRenamer-v0.4.0-windows-x86_64.exe",
                "browser_download_url": "https://github.com/D9521/BaRenamer/releases/download/v0.4.0/BaRenamer-v0.4.0-windows-x86_64.exe",
                "size": 12000000
            },
            {
                "name": "SHA256SUMS.txt",
                "browser_download_url": "https://github.com/D9521/BaRenamer/releases/download/v0.4.0/SHA256SUMS.txt",
                "size": 215
            }
        ]
    }"#;

    let res = parse_github_release_json(sample_json, "0.3.0").unwrap();
    match res {
        UpdateCheckResult::Available(info) => {
            assert_eq!(info.tag_name, "v0.4.0");
            assert_eq!(info.exe_asset_name, "BaRenamer-v0.4.0-windows-x86_64.exe");
            assert!(info.sha256sums_url.is_some());
            assert_eq!(info.notes, "新增自動更新功能");
        }
        other => panic!("expected Available, got {other:?}"),
    }

    // Same or newer local version -> UpToDate
    assert!(matches!(
        parse_github_release_json(sample_json, "0.4.0").unwrap(),
        UpdateCheckResult::UpToDate { .. }
    ));

    // 4. SHA-256 parsing & file hashing
    let tmp = tempdir().unwrap();
    let exe_path = tmp.path().join("BaRenamer.exe");
    let staged_path = staging_exe_path(&exe_path);
    fs::write(&exe_path, b"OLD_BINARY_V3").unwrap();
    fs::write(&staged_path, b"NEW_BINARY_V4").unwrap();

    let actual_sha = compute_file_sha256(&staged_path).unwrap();
    let sums = format!(
        "\u{feff}0000000000000000000000000000000000000000000000000000000000000000  other.zip\n{actual_sha}  BaRenamer-v0.4.0-windows-x86_64.exe\n"
    );
    assert_eq!(
        parse_sha256_for_asset(&sums, "BaRenamer-v0.4.0-windows-x86_64.exe").as_deref(),
        Some(actual_sha.as_str())
    );

    // 5. Atomic executable swap & cleanup
    apply_staged_executable(&exe_path, &staged_path).unwrap();
    assert_eq!(fs::read(&exe_path).unwrap(), b"NEW_BINARY_V4");
    assert_eq!(fs::read(backup_exe_path(&exe_path)).unwrap(), b"OLD_BINARY_V3");
    assert!(!staged_path.exists());

    cleanup_update_artifacts(&exe_path);
    assert!(!backup_exe_path(&exe_path).exists());
    assert_eq!(fs::read(&exe_path).unwrap(), b"NEW_BINARY_V4");
}

#[test]
#[ignore = "requires live internet access to GitHub Releases"]
fn test_live_github_winhttp_check_and_verified_download() {
    use barenamer::core::updater::{check_latest_release, download_and_verify_release};
    use std::sync::atomic::AtomicBool;

    // 1. Live WinHTTP API check against D9521/BaRenamer (v0.3.0 is current, so UpToDate)
    let check = check_latest_release().expect("live GitHub API check via WinHTTP must succeed");
    println!("Live check result: {check:?}");

    // 2. Also simulate an older local version "0.1.0" to test full download + SHA256SUMS.txt + PE check!
    let json_raw = {
        // Re-fetch release metadata by parsing a known v0.3.0 download URL via live download_and_verify_release
        barenamer::core::updater::ReleaseInfo {
            tag_name: "v0.3.0".to_string(),
            version: SemVer::parse("0.3.0").unwrap(),
            html_url: "https://github.com/D9521/BaRenamer/releases/tag/v0.3.0".to_string(),
            notes: String::new(),
            exe_asset_name: "BaRenamer-v0.3.0-windows-x86_64.exe".to_string(),
            exe_download_url: "https://github.com/D9521/BaRenamer/releases/download/v0.3.0/BaRenamer-v0.3.0-windows-x86_64.exe".to_string(),
            exe_size: 12_041_216,
            sha256sums_url: Some("https://github.com/D9521/BaRenamer/releases/download/v0.3.0/SHA256SUMS.txt".to_string()),
        }
    };
    let tmp = tempdir().unwrap();
    let fake_exe = tmp.path().join("BaRenamer.exe");
    fs::write(&fake_exe, b"MZ_OLD").unwrap();
    let cancel = AtomicBool::new(false);
    let mut last_done = 0u64;
    let staged = download_and_verify_release(&json_raw, &fake_exe, &cancel, |done, _total| {
        last_done = done;
    })
    .expect("live GitHub download + SHA-256 verification must succeed");
    println!("Downloaded & SHA-256 verified {last_done} bytes -> {}", staged.display());
    assert!(staged.is_file());
    assert!(last_done > 5_000_000);
}
