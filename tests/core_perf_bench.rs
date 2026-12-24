//! Performance benchmark tests for 10,000 and 50,000 simulated files.
//!
//! Run in release mode to measure real production latency:
//! `cargo test --release --test core_perf_bench -- --nocapture`

use barenamer::core::collision::resolve_collisions;
use barenamer::core::metadata::MetadataCache;
use barenamer::core::model::{ApplyTo, BatchMode, ConflictPolicy, DirPool, FileEntry};
use barenamer::core::pipeline::{
    CaseMode, CompiledPipeline, MethodNode, RenameMethod, ReplaceOccurrence,
};
use std::path::PathBuf;
use std::time::Instant;

fn generate_entries(count: usize, num_dirs: usize) -> (DirPool, Vec<FileEntry>) {
    let mut dirs = DirPool::new();
    let dir_ids: Vec<u32> = (0..num_dirs)
        .map(|d| dirs.intern(&PathBuf::from(format!(r"D:\Media\Batch_{d:03}"))))
        .collect();

    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let dir_id = dir_ids[i % num_dirs];
        let name = format!("DSC_{i:06}_Vacation_Photo.JPG");
        entries.push(FileEntry::new(
            u32::try_from(i).unwrap(),
            dir_id,
            name,
            false,
            2_500_000 + (i as u64),
            1_721_395_200,
            1_704_153_600,
        ));
    }
    (dirs, entries)
}

fn run_benchmark(count: usize) -> (f64, f64, usize) {
    let (dirs, entries) = generate_entries(count, 50);

    let methods = vec![
        MethodNode::new(
            1,
            RenameMethod::Replace {
                find: "Vacation_Photo".into(),
                replace_with: "TaiwanTrip".into(),
                is_regex: false,
                is_wildcard: false,
                case_sensitive: true,
                occurrence: ReplaceOccurrence::All,
                apply_to: ApplyTo::Name,
            },
        ),
        MethodNode::new(
            2,
            RenameMethod::Add {
                text: "<Inc Nr:1:1:5>_".into(),
                position: 0,
                backwards: false,
                apply_to: ApplyTo::Name,
            },
        ),
        MethodNode::new(
            3,
            RenameMethod::NewCase {
                mode: CaseMode::Lower,
                apply_to: ApplyTo::Extension,
            },
        ),
    ];

    let mut cache = MetadataCache::new();
    let t0 = Instant::now();
    let compiled = CompiledPipeline::compile(&methods).unwrap();
    let mut previews = compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    let pipeline_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let stats = resolve_collisions(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Rename,
        None,
        ConflictPolicy::Fail,
        false,
    );
    let collision_ms = t1.elapsed().as_secs_f64() * 1000.0;

    assert_eq!(stats.total, count);
    assert_eq!(stats.changed, count);
    assert_eq!(stats.conflicts, 0);
    assert_eq!(stats.errors, 0);
    assert_eq!(cache.exif_disk_reads(), 0);
    assert_eq!(cache.audio_disk_reads(), 0);

    (pipeline_ms, collision_ms, dirs.len())
}

#[test]
fn bench_10k_and_50k_preview_recalculation() {
    let (p10, c10, d10) = run_benchmark(10_000);
    let (p50, c50, d50) = run_benchmark(50_000);

    println!(
        "[PERF 10,000 files | {d10} dirs] pipeline: {p10:.2} ms | collision: {c10:.2} ms | total: {:.2} ms",
        p10 + c10
    );
    println!(
        "[PERF 50,000 files | {d50} dirs] pipeline: {p50:.2} ms | collision: {c50:.2} ms | total: {:.2} ms",
        p50 + c50
    );

    // Enforce strict < 50ms total preview target in release builds!
    #[cfg(not(debug_assertions))]
    assert!(
        p50 + c50 < 50.0,
        "50,000 files preview recalculation exceeded 50ms budget: {:.2} ms",
        p50 + c50
    );
}
