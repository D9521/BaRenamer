//! Headless command-line runner (`BaRenamer --cli ...`, modeled on Advanced Renamer's `ARenC`).
//!
//! Pure core module (zero Slint/GUI dependencies) so CLI batch runs are fast, deterministic,
//! and directly verifiable via integration tests.

use crate::core::collision::{CollisionOptions, resolve_collisions_with_options};
use crate::core::config::StorageLayout;
use crate::core::csv_io::{CsvMatchMode, CsvTable};
use crate::core::executor::{ExecutionReport, collect_operations, execute_plan, plan_execution};
use crate::core::metadata::MetadataCache;
use crate::core::model::{BatchMode, ConflictPolicy, DirPool, FileEntry};
use crate::core::pipeline::{CompiledPipeline, EvalOptions};
use crate::core::preset::{list_saved_presets, load_preset};
use crate::core::scanner::{ScanOptions, scan_paths_into};
use crate::core::undo::UndoStore;
use std::path::{Path, PathBuf};

/// Parsed arguments for headless CLI execution.
#[expect(
    clippy::struct_excessive_bools,
    reason = "CLI boolean flags map 1:1 to standard command-line switches"
)]
#[derive(Debug, Clone)]
pub struct CliArgs {
    pub preset: Option<String>,
    pub mode: BatchMode,
    pub target_dir: Option<PathBuf>,
    pub conflict_policy: ConflictPolicy,
    pub recursive: bool,
    pub extensions: String,
    pub include_dirs: bool,
    pub dirs_only: bool,
    pub pair_renaming: bool,
    pub csv_path: Option<PathBuf>,
    pub csv_has_header: bool,
    pub csv_match_by_name: bool,
    pub dry_run: bool,
    pub portable: bool,
    pub show_help: bool,
    pub inputs: Vec<PathBuf>,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            preset: None,
            mode: BatchMode::Rename,
            target_dir: None,
            conflict_policy: ConflictPolicy::Fail,
            recursive: false,
            extensions: String::new(),
            include_dirs: false,
            dirs_only: false,
            pair_renaming: false,
            csv_path: None,
            csv_has_header: true,
            csv_match_by_name: false,
            dry_run: false,
            portable: false,
            show_help: false,
            inputs: Vec::new(),
        }
    }
}

/// Summary returned by `run_headless_cli`.
#[derive(Debug, Clone)]
pub struct CliSummary {
    pub scanned: usize,
    pub changed: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub dry_run: bool,
    pub output_lines: Vec<String>,
}

/// Returns concise usage text for `--cli --help`.
#[must_use]
pub const fn cli_help_text() -> &'static str {
    "BaRenamer Headless CLI (ARenC 模式)\n\
用法:\n  BaRenamer.exe --cli --preset <預設名稱|檔案.json> [選項] <檔案或資料夾...>\n\n\
選項:\n\
  --preset <name|path>     載入已儲存的預設方案名稱，或指定 .json 預設檔路徑\n\
  --mode <rename|copy|move> 執行模式（預設 rename）\n\
  --target-dir <dir>       複製／移動目標目錄（支援動態歸檔標籤，如 D:\\Photos\\<Img Year>）\n\
  --conflict <fail|number|ignore> 衝突處理規則（預設 fail）\n\
  -r, --recursive          遞迴掃描資料夾\n\
  --ext <jpg,png>          僅處理指定副檔名（逗號分隔）\n\
  --include-dirs           掃描時同時包含資料夾\n\
  --dirs-only              僅掃描資料夾\n\
  --pair-renaming          啟用同名伴生檔成對改名（如 JPG + RAW）\n\
  --csv <file.csv>         匯入 CSV 供 <CSV:N> 標籤使用\n\
  --csv-by-name            CSV 改依第 1 欄檔名匹配（預設依序）\n\
  --csv-no-header          CSV 首列不視為標題列\n\
  --dry-run                僅預覽並列印計畫變更，不實際寫入磁碟\n\
  --portable               使用便攜模式目錄尋找預設與寫入撤銷日誌\n\
  -h, --help               顯示此說明"
}

/// Parses CLI arguments (excluding the executable name).
///
/// # Errors
/// Returns a human-readable error message when an option value is missing or invalid.
pub fn parse_cli_args(args: &[String]) -> Result<CliArgs, String> {
    let mut out = CliArgs::default();
    let mut i = 0usize;
    let mut positional_only = false;
    while let Some(arg) = args.get(i) {
        if positional_only {
            out.inputs.push(PathBuf::from(arg));
            i += 1;
            continue;
        }
        match arg.as_str() {
            "--" => positional_only = true,
            "--cli" => {}
            "-h" | "--help" => out.show_help = true,
            "-r" | "--recursive" => out.recursive = true,
            "--include-dirs" => out.include_dirs = true,
            "--dirs-only" => out.dirs_only = true,
            "--pair-renaming" => out.pair_renaming = true,
            "--csv-by-name" => out.csv_match_by_name = true,
            "--csv-no-header" => out.csv_has_header = false,
            "--dry-run" => out.dry_run = true,
            "--portable" => out.portable = true,
            "--preset" | "--mode" | "--target-dir" | "--conflict" | "--ext" | "--csv" => {
                let val = args
                    .get(i + 1)
                    .filter(|v| !v.starts_with('-'))
                    .ok_or_else(|| format!("參數 {arg} 缺少對應的值"))?;
                apply_cli_kv(&mut out, arg, val)?;
                i += 1;
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(format!("不認識的參數：{other}（請加 --help 查看用法）"));
            }
            path_str => out.inputs.push(PathBuf::from(path_str)),
        }
        i += 1;
    }
    Ok(out)
}

fn apply_cli_kv(out: &mut CliArgs, flag: &str, val: &str) -> Result<(), String> {
    match flag {
        "--preset" => out.preset = Some(val.to_string()),
        "--mode" => out.mode = parse_mode(val)?,
        "--target-dir" => out.target_dir = Some(PathBuf::from(val)),
        "--conflict" => out.conflict_policy = parse_conflict(val)?,
        "--ext" => val.clone_into(&mut out.extensions),
        "--csv" => out.csv_path = Some(PathBuf::from(val)),
        _ => {}
    }
    Ok(())
}

fn parse_mode(val: &str) -> Result<BatchMode, String> {
    match val.to_ascii_lowercase().as_str() {
        "rename" => Ok(BatchMode::Rename),
        "copy" => Ok(BatchMode::Copy),
        "move" => Ok(BatchMode::Move),
        _ => Err(format!(
            "無效的 --mode 值：{val}（僅支援 rename / copy / move）"
        )),
    }
}

fn parse_conflict(val: &str) -> Result<ConflictPolicy, String> {
    match val.to_ascii_lowercase().as_str() {
        "fail" => Ok(ConflictPolicy::Fail),
        "number" | "append" => Ok(ConflictPolicy::AppendNumber),
        "ignore" | "skip" => Ok(ConflictPolicy::Ignore),
        _ => Err(format!(
            "無效的 --conflict 值：{val}（僅支援 fail / number / ignore）"
        )),
    }
}

/// Executes a headless batch rename/copy/move run using `storage` for preset lookup and undo journaling.
///
/// # Errors
/// Returns a descriptive error string on missing inputs, preset load errors, invalid regex,
/// unresolved conflicts, or CSV read errors.
pub fn run_headless_cli(args: &CliArgs, storage: &StorageLayout) -> Result<CliSummary, String> {
    if args.show_help {
        return Ok(help_summary());
    }
    if args.inputs.is_empty() {
        return Err("請至少指定一個輸入檔案或資料夾（使用 --cli --help 查看用法）".to_string());
    }

    let methods = load_cli_methods(args, storage)?;
    let compiled = CompiledPipeline::compile(&methods).map_err(|e| e.to_string())?;
    let csv_table = load_optional_csv(args)?;
    let (dirs, entries) = scan_cli_entries(args)?;

    let ops = evaluate_and_collect_cli_ops(args, &compiled, &entries, &dirs, csv_table.as_ref())?;
    if args.dry_run {
        return Ok(build_dry_run_summary(entries.len(), &ops));
    }

    let (report, undo_warning) = execute_cli_ops(args.mode, ops, storage);
    Ok(build_exec_summary(
        entries.len(),
        &report,
        undo_warning.as_deref(),
    ))
}

fn help_summary() -> CliSummary {
    CliSummary {
        scanned: 0,
        changed: 0,
        succeeded: 0,
        failed: 0,
        dry_run: true,
        output_lines: vec![cli_help_text().to_string()],
    }
}

fn evaluate_and_collect_cli_ops(
    args: &CliArgs,
    compiled: &CompiledPipeline,
    entries: &[crate::core::model::FileEntry],
    dirs: &DirPool,
    csv_table: Option<&CsvTable>,
) -> Result<Vec<crate::core::executor::BatchOperation>, String> {
    let mut meta_cache = MetadataCache::new();
    let dynamic_target_dir = (args.mode != BatchMode::Rename)
        .then(|| args.target_dir.as_deref().and_then(Path::to_str))
        .flatten();
    let eval_opts = EvalOptions {
        cancel_gen: None,
        pair_renaming: args.pair_renaming,
        manual_overrides: None,
        dynamic_target_dir,
        csv_table,
    };
    let mut previews = compiled
        .evaluate_batch_extended(entries, dirs, &mut meta_cache, &eval_opts)
        .ok_or_else(|| "預覽計算被中斷".to_string())?;

    let stats = resolve_collisions_with_options(
        entries,
        dirs,
        &mut previews,
        args.mode,
        args.target_dir.as_deref(),
        args.conflict_policy,
        true,
        &CollisionOptions::default(),
    );
    if stats.conflicts > 0 || stats.errors > 0 {
        return Err(format!(
            "偵測到 {} 個衝突與 {} 個非法檔名，已中止批處理（可改用 --conflict number 或 ignore）",
            stats.conflicts, stats.errors
        ));
    }

    collect_operations(
        entries,
        dirs,
        &previews,
        args.mode,
        args.target_dir.as_deref(),
    )
    .map_err(|e| e.to_string())
}

fn load_cli_methods(
    args: &CliArgs,
    storage: &StorageLayout,
) -> Result<Vec<crate::core::pipeline::MethodNode>, String> {
    let Some(spec) = args.preset.as_deref() else {
        if args.mode != BatchMode::Rename && args.target_dir.is_some() {
            return Ok(Vec::new());
        }
        return Err("請使用 --preset <名稱|檔案.json> 指定改名規則預設".to_string());
    };
    let direct_path = Path::new(spec);
    if direct_path.is_file() {
        return load_preset(direct_path)
            .map(|p| p.methods)
            .map_err(|e| format!("無法載入預設檔 {}：{e}", direct_path.display()));
    }
    let presets = list_saved_presets(&storage.presets_dir());
    let matched = presets
        .into_iter()
        .find(|p| p.name.eq_ignore_ascii_case(spec))
        .ok_or_else(|| format!("找不到預設方案「{spec}」（檔案不存在且預設庫無此名稱）"))?;
    load_preset(&matched.path)
        .map(|p| p.methods)
        .map_err(|e| format!("載入預設「{spec}」失敗：{e}"))
}

fn load_optional_csv(args: &CliArgs) -> Result<Option<CsvTable>, String> {
    let Some(path) = args.csv_path.as_deref() else {
        return Ok(None);
    };
    let mode = if args.csv_match_by_name {
        CsvMatchMode::ByFilenameColumn
    } else {
        CsvMatchMode::ByRowOrder
    };
    CsvTable::load_file(path, args.csv_has_header, mode)
        .map(Some)
        .map_err(|e| format!("讀取 CSV 檔案 {} 失敗：{e}", path.display()))
}

fn scan_cli_entries(args: &CliArgs) -> Result<(DirPool, Vec<FileEntry>), String> {
    for input in &args.inputs {
        if !input.exists() {
            return Err(format!("找不到輸入路徑：{}", input.display()));
        }
    }
    let mut dirs = DirPool::new();
    let mut entries = Vec::new();
    let mut next_id = 1u32;
    let scan_opts = ScanOptions {
        recursive: args.recursive,
        extensions: ScanOptions::parse_extensions(&args.extensions),
        include_files: !args.dirs_only,
        include_dirs: args.include_dirs || args.dirs_only,
        ignore_system_hidden: true,
    };
    let _ = scan_paths_into(
        &args.inputs,
        &scan_opts,
        &mut dirs,
        &mut entries,
        &mut next_id,
    );
    Ok((dirs, entries))
}

fn build_dry_run_summary(
    scanned: usize,
    ops: &[crate::core::executor::BatchOperation],
) -> CliSummary {
    let mut lines = Vec::with_capacity(ops.len() + 1);
    for op in ops {
        lines.push(format!(
            "[DRY-RUN] {} -> {}",
            op.src.display(),
            op.dst.display()
        ));
    }
    lines.push(format!(
        "[DRY-RUN 完成] 掃描 {scanned} 項，預計變更 {} 項（未寫入磁碟）",
        ops.len()
    ));
    CliSummary {
        scanned,
        changed: ops.len(),
        succeeded: 0,
        failed: 0,
        dry_run: true,
        output_lines: lines,
    }
}

fn execute_cli_ops(
    mode: BatchMode,
    ops: Vec<crate::core::executor::BatchOperation>,
    storage: &StorageLayout,
) -> (ExecutionReport, Option<String>) {
    let plan = plan_execution(mode, ops);
    let report = execute_plan(&plan, |_, _| {});
    let undo_warning = if report.succeeded.is_empty() {
        None
    } else {
        let store = UndoStore::with_dir(storage.undo_dir());
        store
            .record_batch(mode, &report.succeeded)
            .err()
            .map(|e| format!("[WARNING] 無法寫入撤銷日誌：{e}"))
    };
    (report, undo_warning)
}

fn build_exec_summary(
    scanned: usize,
    report: &ExecutionReport,
    undo_warning: Option<&str>,
) -> CliSummary {
    let mut lines = Vec::with_capacity(report.failed.len() + 2);
    for (op, reason) in &report.failed {
        lines.push(format!("[FAILED] {} ({reason})", op.src.display()));
    }
    if let Some(warn) = undo_warning {
        lines.push(warn.to_string());
    }
    lines.push(format!(
        "[完成] 掃描 {scanned} 項，成功 {} 項，失敗 {} 項",
        report.succeeded.len(),
        report.failed.len()
    ));
    CliSummary {
        scanned,
        changed: report.succeeded.len() + report.failed.len(),
        succeeded: report.succeeded.len(),
        failed: report.failed.len(),
        dry_run: false,
        output_lines: lines,
    }
}
