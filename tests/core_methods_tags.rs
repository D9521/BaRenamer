//! Comprehensive unit & integration tests for all 10 renaming methods, tag engine,
//! lazy EXIF/audio loading, presets, and Windows context menu specs.

use barenamer::core::error::CoreError;
use barenamer::core::metadata::MetadataCache;
use barenamer::core::model::{ApplyTo, DirPool, FileEntry};
use barenamer::core::pipeline::{
    CaseMode, CompiledPipeline, MethodNode, RenameMethod, RenumberMode, ReplaceOccurrence,
    ReplacePair, TrimMode,
};
use barenamer::core::preset::{PresetFile, load_preset, save_preset};
use barenamer::core::shell_ext::build_context_menu_specs;
use std::path::Path;
use std::sync::atomic::AtomicU64;
use tempfile::tempdir;

fn make_fixture(names: &[&str]) -> (DirPool, Vec<FileEntry>) {
    let mut dirs = DirPool::new();
    let dir_id = dirs.intern(Path::new(r"C:\Photos\Trip2025"));
    let entries = names
        .iter()
        .enumerate()
        .map(|(i, &name)| {
            FileEntry::new(
                u32::try_from(i).unwrap(),
                dir_id,
                name,
                false,
                1024 * (i as u64 + 1),
                1_721_395_200, // 2024-07-19 UTC
                1_704_153_600, // 2024-01-02 UTC
            )
        })
        .collect();
    (dirs, entries)
}

fn run_methods(dirs: &DirPool, entries: &[FileEntry], methods: Vec<RenameMethod>) -> Vec<String> {
    let nodes: Vec<MethodNode> = methods
        .into_iter()
        .enumerate()
        .map(|(i, m)| MethodNode::new(u32::try_from(i).unwrap(), m))
        .collect();
    let compiled = CompiledPipeline::compile(&nodes).expect("pipeline compiles");
    let mut cache = MetadataCache::new();
    let results = compiled
        .evaluate_batch(entries, dirs, &mut cache, None)
        .expect("not cancelled");
    entries
        .iter()
        .zip(results)
        .map(|(e, r)| r.new_name.map_or_else(|| e.name.to_string(), String::from))
        .collect()
}

#[test]
fn test_method_1_new_name_and_tags() {
    let mut dirs = DirPool::new();
    let dir_a = dirs.intern(Path::new(r"C:\Archive\Alpha"));
    let dir_b = dirs.intern(Path::new(r"C:\Archive\Beta"));
    let entries = vec![
        FileEntry::new(
            0,
            dir_a,
            "hello_world_01.jpg",
            false,
            100,
            1_721_395_200,
            1_704_153_600,
        ),
        FileEntry::new(
            1,
            dir_a,
            "foo_bar_02.png",
            false,
            200,
            1_721_395_200,
            1_704_153_600,
        ),
        FileEntry::new(
            2,
            dir_b,
            "gamma_delta.txt",
            false,
            300,
            1_721_395_200,
            1_704_153_600,
        ),
    ];

    let out = run_methods(
        &dirs,
        &entries,
        vec![RenameMethod::NewName {
            pattern: "<DirName:2>_<DirName:1>_<Word:2>_<Inc Nr:10:5:3:dir>_<Inc Alpha:A>".into(),
            apply_to: ApplyTo::Name,
        }],
    );

    assert_eq!(out[0], "Archive_Alpha_world_010_A.jpg");
    assert_eq!(out[1], "Archive_Alpha_bar_015_B.png");
    assert_eq!(out[2], "Archive_Beta_delta_010_C.txt");
}

#[test]
fn test_substr_and_alpha_rollover() {
    let (dirs, entries) = make_fixture(&["abcdefgh.txt", "12345678.txt"]);
    let out = run_methods(
        &dirs,
        &entries,
        vec![RenameMethod::NewName {
            pattern: "<Substr:2:3>_<Substr:-2:2>_<Inc Alpha:z:1>".into(),
            apply_to: ApplyTo::Name,
        }],
    );
    assert_eq!(out[0], "bcd_gh_z.txt");
    assert_eq!(out[1], "234_78_aa.txt");
}

#[test]
fn test_method_2_replace_plain_regex_occurrences_and_scope() {
    let (dirs, entries) = make_fixture(&["IMG_01_IMG.JPG", "photo_IMG_IMG.jpeg"]);

    // Plain case-insensitive, first occurrence only
    let out_first = run_methods(
        &dirs,
        &entries,
        vec![RenameMethod::Replace {
            find: "img".into(),
            replace_with: "PIC".into(),
            is_regex: false,
            is_wildcard: false,
            case_sensitive: false,
            occurrence: ReplaceOccurrence::First,
            apply_to: ApplyTo::Name,
        }],
    );
    assert_eq!(out_first[0], "PIC_01_IMG.JPG");
    assert_eq!(out_first[1], "photo_PIC_IMG.jpeg");

    // Last occurrence only
    let out_last = run_methods(
        &dirs,
        &entries,
        vec![RenameMethod::Replace {
            find: "IMG".into(),
            replace_with: "END".into(),
            is_regex: false,
            is_wildcard: false,
            case_sensitive: true,
            occurrence: ReplaceOccurrence::Last,
            apply_to: ApplyTo::Name,
        }],
    );
    assert_eq!(out_last[0], "IMG_01_END.JPG");
    assert_eq!(out_last[1], "photo_IMG_END.jpeg");

    // Regex capture group + extension scope
    let out_regex = run_methods(
        &dirs,
        &entries,
        vec![
            RenameMethod::Replace {
                find: r"(\d+)".into(),
                replace_with: "[$1]".into(),
                is_regex: true,
                is_wildcard: false,
                case_sensitive: true,
                occurrence: ReplaceOccurrence::All,
                apply_to: ApplyTo::Name,
            },
            RenameMethod::Replace {
                find: "jpeg".into(),
                replace_with: "jpg".into(),
                is_regex: false,
                is_wildcard: false,
                case_sensitive: false,
                occurrence: ReplaceOccurrence::All,
                apply_to: ApplyTo::Extension,
            },
        ],
    );
    assert_eq!(out_regex[0], "IMG_[01]_IMG.JPG");
    assert_eq!(out_regex[1], "photo_IMG_IMG.jpg");
}

#[test]
fn test_method_3_remove_forward_backwards_and_cjk() {
    let (dirs, entries) = make_fixture(&["台北旅遊照片01.jpg", "abcdef.txt"]);

    let out_fwd = run_methods(
        &dirs,
        &entries,
        vec![RenameMethod::Remove {
            start: 1,
            count: 2,
            backwards: false,
            apply_to: ApplyTo::Name,
        }],
    );
    assert_eq!(out_fwd[0], "旅遊照片01.jpg");
    assert_eq!(out_fwd[1], "cdef.txt");

    let out_backward = run_methods(
        &dirs,
        &entries,
        vec![RenameMethod::Remove {
            start: 1,
            count: 2,
            backwards: true,
            apply_to: ApplyTo::Name,
        }],
    );
    assert_eq!(out_backward[0], "台北旅遊照片.jpg");
    assert_eq!(out_backward[1], "abcd.txt");
}

#[test]
fn test_method_4_remove_pattern() {
    let (dirs, entries) = make_fixture(&["[Draft]_Report_2025_(copy).pdf"]);
    let out = run_methods(
        &dirs,
        &entries,
        vec![RenameMethod::RemovePattern {
            pattern: r"\[[^\]]+\]_?|_\(copy\)".into(),
            is_regex: true,
            is_wildcard: false,
            case_sensitive: false,
            apply_to: ApplyTo::Name,
        }],
    );
    assert_eq!(out[0], "Report_2025.pdf");
}

#[test]
fn test_method_5_add_with_tags_and_backwards() {
    let (dirs, entries) = make_fixture(&["note.md", "log.md"]);
    let out = run_methods(
        &dirs,
        &entries,
        vec![
            RenameMethod::Add {
                text: "<Inc Nr:1:1:2>_".into(),
                position: 0,
                backwards: false,
                apply_to: ApplyTo::Name,
            },
            RenameMethod::Add {
                text: "_final".into(),
                position: 0,
                backwards: true,
                apply_to: ApplyTo::Name,
            },
        ],
    );
    assert_eq!(out[0], "01_note_final.md");
    assert_eq!(out[1], "02_log_final.md");
}

#[test]
fn test_method_6_new_case_all_modes() {
    let (dirs, entries) = make_fixture(&["hELLo_wORld-test.TXT"]);

    let cases = [
        (CaseMode::Lower, "hello_world-test.TXT"),
        (CaseMode::Upper, "HELLO_WORLD-TEST.TXT"),
        (CaseMode::Title, "Hello_World-Test.TXT"),
        (CaseMode::Sentence, "Hello_world-test.TXT"),
        (CaseMode::Invert, "HellO_WorLD-TEST.TXT"),
    ];
    for (mode, expected) in cases {
        let out = run_methods(
            &dirs,
            &entries,
            vec![RenameMethod::NewCase {
                mode,
                apply_to: ApplyTo::Name,
            }],
        );
        assert_eq!(out[0], expected, "failed for CaseMode::{mode:?}");
    }
}

#[test]
fn test_method_7_trim() {
    let (dirs, entries) = make_fixture(&["  __hello__  .txt"]);
    let out = run_methods(
        &dirs,
        &entries,
        vec![
            RenameMethod::Trim {
                mode: TrimMode::Both,
                chars: String::new(),
                apply_to: ApplyTo::Name,
            },
            RenameMethod::Trim {
                mode: TrimMode::Both,
                chars: "_".into(),
                apply_to: ApplyTo::Name,
            },
        ],
    );
    assert_eq!(out[0], "hello.txt");
}

#[test]
fn test_method_8_renumber_relative_and_sequential() {
    let (dirs, entries) = make_fixture(&["ep1_part9.mkv", "ep2_part10.mkv"]);

    let rel = run_methods(
        &dirs,
        &entries,
        vec![RenameMethod::Renumber {
            number_index: 1,
            mode: RenumberMode::Relative { offset: 10 },
            zero_pad: 3,
            apply_to: ApplyTo::Name,
        }],
    );
    assert_eq!(rel[0], "ep011_part9.mkv");
    assert_eq!(rel[1], "ep012_part10.mkv");

    let seq = run_methods(
        &dirs,
        &entries,
        vec![RenameMethod::Renumber {
            number_index: -1,
            mode: RenumberMode::Sequential {
                start: 100,
                step: 2,
                reset_per_dir: false,
            },
            zero_pad: 4,
            apply_to: ApplyTo::Name,
        }],
    );
    assert_eq!(seq[0], "ep1_part0100.mkv");
    assert_eq!(seq[1], "ep2_part0102.mkv");
}

#[test]
fn test_method_9_move_slice() {
    let (dirs, entries) = make_fixture(&["2025-照片集.jpg", "abcdef.txt"]);
    // Move first 5 chars ("2025-") to the end
    let out = run_methods(
        &dirs,
        &entries,
        vec![RenameMethod::Move {
            start: 1,
            count: 5,
            dest: 0,
            backwards_src: false,
            backwards_dest: true,
            apply_to: ApplyTo::Name,
        }],
    );
    assert_eq!(out[0], "照片集2025-.jpg");
    assert_eq!(out[1], "fabcde.txt");
}

#[test]
fn test_method_10_list_replace_and_chaining() {
    let (dirs, entries) = make_fixture(&["  IMG_001_RAW_Copy.JPG  "]);
    let out = run_methods(
        &dirs,
        &entries,
        vec![
            RenameMethod::Trim {
                mode: TrimMode::Both,
                chars: String::new(),
                apply_to: ApplyTo::NameAndExtension,
            },
            RenameMethod::ListReplace {
                pairs: vec![
                    ReplacePair {
                        find: "IMG".into(),
                        replace_with: "DSC".into(),
                    },
                    ReplacePair {
                        find: "_Copy".into(),
                        replace_with: String::new(),
                    },
                ],
                case_sensitive: false,
                is_regex: false,
                apply_to: ApplyTo::Name,
            },
            RenameMethod::NewCase {
                mode: CaseMode::Lower,
                apply_to: ApplyTo::Extension,
            },
        ],
    );
    assert_eq!(out[0], "DSC_001_RAW.jpg");
}

#[test]
fn test_invalid_regex_returns_error_without_panic() {
    let nodes = vec![MethodNode::new(
        0,
        RenameMethod::Replace {
            find: "([unclosed".into(),
            replace_with: "x".into(),
            is_regex: true,
            is_wildcard: false,
            case_sensitive: true,
            occurrence: ReplaceOccurrence::All,
            apply_to: ApplyTo::Name,
        },
    )];
    let err = CompiledPipeline::compile(&nodes).err().expect("must error");
    assert!(matches!(
        err,
        CoreError::InvalidRegex {
            method_index: 0,
            ..
        }
    ));
}

#[test]
fn test_generation_cancellation_aborts_preview() {
    let (dirs, entries) = make_fixture(&["a.txt", "b.txt"]);
    let nodes = vec![MethodNode::new(
        0,
        RenameMethod::NewCase {
            mode: CaseMode::Upper,
            apply_to: ApplyTo::Name,
        },
    )];
    let compiled = CompiledPipeline::compile(&nodes).unwrap();
    let generation = AtomicU64::new(2);
    let mut cache = MetadataCache::new();
    // Pass stale expected generation `1` while current atomic is `2`.
    let aborted = compiled.evaluate_batch(&entries, &dirs, &mut cache, Some((&generation, 1)));
    assert!(aborted.is_none());
}

/// Builds a minimal valid JPEG containing an EXIF APP1 block with Make="Canon", Model="EOS R5",
/// and DateTimeOriginal="2025:08:14 10:20:30".
fn build_minimal_exif_jpeg() -> Vec<u8> {
    // Little-endian TIFF header + IFD0 (Make, Model, ExifIFDPointer) + ExifIFD (DateTimeOriginal)
    let make_bytes = b"Canon\0";
    let model_bytes = b"EOS R5\0";
    let dt_bytes = b"2025:08:14 10:20:30\0";

    let mut tiff = Vec::new();
    // TIFF header: "II", 42, offset to IFD0 = 8
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());

    // IFD0 at offset 8: 3 entries -> 2 + 3*12 + 4 = 42 bytes -> ends at 50
    let ifd0_end = 8u32 + 2 + 3 * 12 + 4;
    let make_len = u32::try_from(make_bytes.len()).unwrap();
    let model_len = u32::try_from(model_bytes.len()).unwrap();
    let dt_len = u32::try_from(dt_bytes.len()).unwrap();
    let make_off = ifd0_end;
    let model_off = make_off + make_len;
    let exif_ifd_off = model_off + model_len;
    // ExifIFD: 1 entry -> 2 + 12 + 4 = 18 bytes
    let dt_off = exif_ifd_off + 18;

    tiff.extend_from_slice(&3u16.to_le_bytes());
    // Tag 0x010F Make (ASCII=2)
    tiff.extend_from_slice(&0x010Fu16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&make_len.to_le_bytes());
    tiff.extend_from_slice(&make_off.to_le_bytes());
    // Tag 0x0110 Model (ASCII=2)
    tiff.extend_from_slice(&0x0110u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&model_len.to_le_bytes());
    tiff.extend_from_slice(&model_off.to_le_bytes());
    // Tag 0x8769 ExifIFDPointer (LONG=4)
    tiff.extend_from_slice(&0x8769u16.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&exif_ifd_off.to_le_bytes());
    // Next IFD offset = 0
    tiff.extend_from_slice(&0u32.to_le_bytes());

    assert_eq!(u32::try_from(tiff.len()).unwrap(), make_off);
    tiff.extend_from_slice(make_bytes);
    assert_eq!(u32::try_from(tiff.len()).unwrap(), model_off);
    tiff.extend_from_slice(model_bytes);
    assert_eq!(u32::try_from(tiff.len()).unwrap(), exif_ifd_off);

    // ExifIFD: 1 entry (DateTimeOriginal 0x9003)
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x9003u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&dt_len.to_le_bytes());
    tiff.extend_from_slice(&dt_off.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());

    assert_eq!(u32::try_from(tiff.len()).unwrap(), dt_off);
    tiff.extend_from_slice(dt_bytes);

    let mut jpeg = Vec::new();
    jpeg.extend_from_slice(&[0xFF, 0xD8]); // SOI
    jpeg.extend_from_slice(&[0xFF, 0xE1]); // APP1
    let payload_len = u16::try_from(2 + 6 + tiff.len()).unwrap();
    jpeg.extend_from_slice(&payload_len.to_be_bytes());
    jpeg.extend_from_slice(b"Exif\0\0");
    jpeg.extend_from_slice(&tiff);
    jpeg.extend_from_slice(&[0xFF, 0xD9]); // EOI
    jpeg
}

#[test]
fn test_lazy_exif_is_never_read_unless_tag_requested_and_caches_reads() {
    let dir = tempdir().unwrap();
    let img_path = dir.path().join("shot.jpg");
    std::fs::write(&img_path, build_minimal_exif_jpeg()).unwrap();

    let mut dirs = DirPool::new();
    let dir_id = dirs.intern(dir.path());
    let entries = vec![FileEntry::new(0, dir_id, "shot.jpg", false, 100, 0, 0)];
    let mut cache = MetadataCache::new();

    // 1. Evaluate a regular pipeline without EXIF/audio tags -> ZERO disk reads!
    let plain_nodes = vec![MethodNode::new(
        0,
        RenameMethod::NewName {
            pattern: "<Name>_<Inc Nr:1:1:3>".into(),
            apply_to: ApplyTo::Name,
        },
    )];
    let plain_compiled = CompiledPipeline::compile(&plain_nodes).unwrap();
    assert!(!plain_compiled.requirements().needs_exif);
    assert!(!plain_compiled.requirements().needs_audio);
    plain_compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(
        cache.exif_disk_reads(),
        0,
        "EXIF must NOT be read lazily without <Img> tags"
    );
    assert_eq!(
        cache.audio_disk_reads(),
        0,
        "Audio must NOT be read lazily without <Audio> tags"
    );

    // 2. Evaluate a pipeline with <Img ...> tags -> reads EXIF once & extracts exact fields!
    let exif_nodes = vec![MethodNode::new(
        0,
        RenameMethod::NewName {
            pattern: "<Img Year>-<Img Month>-<Img Day>_<Img CameraMake>_<Img CameraModel>".into(),
            apply_to: ApplyTo::Name,
        },
    )];
    let exif_compiled = CompiledPipeline::compile(&exif_nodes).unwrap();
    assert!(exif_compiled.requirements().needs_exif);
    let res1 = exif_compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(
        res1[0].new_name.as_deref(),
        Some("2025-08-14_Canon_EOS R5.jpg")
    );
    assert_eq!(cache.exif_disk_reads(), 1);
    assert_eq!(cache.audio_disk_reads(), 0);

    // 3. Second evaluation hits cache -> disk reads remain 1!
    let _res2 = exif_compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    assert_eq!(cache.exif_disk_reads(), 1);
}

#[test]
fn test_preset_json_roundtrip_and_version_guard() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("my_preset.json");
    let preset = PresetFile::new(
        "相機照片整理",
        vec![
            MethodNode::new(
                1,
                RenameMethod::NewName {
                    pattern: "<Year><Month><Day>_<Inc Nr:1:1:4>".into(),
                    apply_to: ApplyTo::Name,
                },
            ),
            MethodNode::new(
                2,
                RenameMethod::NewCase {
                    mode: CaseMode::Lower,
                    apply_to: ApplyTo::Extension,
                },
            ),
        ],
    );

    save_preset(&path, &preset).unwrap();
    let loaded = load_preset(&path).unwrap();
    assert_eq!(loaded, preset);

    // Unsupported future version rejected cleanly
    let bad_path = dir.path().join("future.json");
    std::fs::write(&bad_path, r#"{"version":99,"name":"x","methods":[]}"#).unwrap();
    let err = load_preset(&bad_path).unwrap_err();
    assert!(matches!(err, CoreError::UnsupportedPresetVersion(99)));
}

#[test]
fn test_windows_context_menu_spec_builder() {
    let specs = build_context_menu_specs(Path::new(r"C:\Tools\BaRenamer.exe"));
    assert_eq!(specs.len(), 3);
    assert_eq!(specs[0].key_path, r"Software\Classes\*\shell\BaRenamer");
    assert_eq!(specs[0].command, "\"C:\\Tools\\BaRenamer.exe\" \"%1\"");
    assert_eq!(
        specs[1].key_path,
        r"Software\Classes\Directory\shell\BaRenamer"
    );
    assert_eq!(
        specs[2].key_path,
        r"Software\Classes\Directory\Background\shell\BaRenamer"
    );
    assert_eq!(specs[2].command, "\"C:\\Tools\\BaRenamer.exe\" \"%V\"");
    assert_eq!(specs[0].multi_select_model, "Document");
    assert_eq!(specs[1].multi_select_model, "Document");
    assert!(specs[0].label.contains("BaRenamer"));
}
