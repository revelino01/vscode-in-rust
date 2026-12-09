//! RustCode Performance Budget Enforcement Benchmark
//!
//! Measures end-to-end RustCode workloads with warm-up iterations and p95 percentiles,
//! compares against v2.0 target limits (optionally scaled by `RUSTCODE_PERF_BUDGET_SCALE`),
//! checks the release binary size (`RUSTCODE_BINARY_BUDGET_MB`, default `80` MiB),
//! emits console + JSON + optional `$GITHUB_STEP_SUMMARY` reports, and exits non-zero
//! when enforcement is active (default, `--check`, or `RUSTCODE_ENFORCE_BUDGETS=1`).
//!
//! Flags:
//!   --check              Enforce all measured budgets and exit non-zero on failure
//!   --json-out <path>    Write an additional copy of the JSON report to `<path>`
//!   --bench              Ignored (passed by `cargo bench` to custom harness binaries)
//!   -h, --help           Print usage summary and exit

use rustcode_app::RustCodeContext;
use rustcode_editor::{EditorView, PieceTable};
use rustcode_ext_host::DiagnosticCollectionManager;
use rustcode_platform::bench_support::{
    current_rss_bytes, current_vm_size_bytes, BenchmarkStats, BudgetReport, PerfBudget,
    BYTES_PER_MIB,
};
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::path_to_file_uri;
use rustcode_platform::render::{
    InputEvent, KeyCode, KeyEvent, MockRenderSurface, Point, Rect, ScrollEvent,
};
use rustcode_protocols::lsp::{
    DiagnosticCode, DiagnosticSeverity, LspDiagnostic, LspPosition, LspRange,
};
use rustcode_workbench::search::{try_search_text, SearchQuery};
use rustcode_workbench::{FocusedRegion, Workspace, WorkspaceFolder};
use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// Cold start (to editable) p95 budget (ms).
const BUDGET_COLD_START_P95_MS: f64 = 500.0;
/// Idle empty-window resident set size budget (MiB).
const BUDGET_IDLE_RSS_MB: f64 = 120.0;
/// Active resident set size budget for 20 open files and stress fixture (MiB).
const BUDGET_ACTIVE_RSS_MB: f64 = 350.0;
/// Keystroke latency (edit + workbench frame) p95 budget (ms).
const BUDGET_KEYSTROKE_P95_MS: f64 = 3.0;
/// Open 1 MB file (disk -> ready -> render) p95 budget (ms).
const BUDGET_OPEN_1MB_P95_MS: f64 = 50.0;
/// Workspace search across 100K files p95 budget (ms).
const BUDGET_WORKSPACE_SEARCH_100K_P95_MS: f64 = 1000.0;
/// Frame pacing (120 FPS = 1000 / 120 ms) p95 budget (ms).
const BUDGET_FRAME_PACING_P95_MS: f64 = 8.33;
/// Default release `rustcode` executable size budget (MiB).
const DEFAULT_BINARY_BUDGET_MB: f64 = 80.0;

#[derive(Debug, Clone)]
struct CliOptions {
    enforce_budgets: bool,
    json_out: Option<PathBuf>,
    require_release_bin: bool,
}

fn env_flag(name: &str) -> Option<bool> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim();
    if trimmed == "1"
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if trimmed == "0"
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

fn parse_binary_budget_mb() -> Result<f64, String> {
    let Some(raw) = std::env::var("RUSTCODE_BINARY_BUDGET_MB")
        .ok()
        .filter(|v| !v.trim().is_empty())
    else {
        return Ok(DEFAULT_BINARY_BUDGET_MB);
    };
    let parsed = raw.trim().parse::<f64>().map_err(|_| {
        format!("Invalid RUSTCODE_BINARY_BUDGET_MB='{raw}' (expected positive finite number)")
    })?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return Err(format!(
            "Invalid RUSTCODE_BINARY_BUDGET_MB='{raw}' (expected positive finite number)"
        ));
    }
    Ok(parsed)
}

fn parse_cli_options() -> CliOptions {
    let mut explicit_check = false;
    let mut json_out = std::env::var_os("RUSTCODE_PERF_JSON_PATH")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--bench" {
            continue;
        } else if arg == "--check" {
            explicit_check = true;
        } else if arg == "--json-out" {
            let Some(val) = args.next() else {
                eprintln!("--json-out requires a file path");
                std::process::exit(2);
            };
            json_out = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--json-out=") {
            if val.is_empty() {
                eprintln!("--json-out requires a non-empty file path");
                std::process::exit(2);
            }
            json_out = Some(PathBuf::from(val));
        } else if arg == "-h" || arg == "--help" {
            println!("Usage: perf_budgets [--check] [--json-out <path>]");
            println!("Env: RUSTCODE_ENFORCE_BUDGETS=1|0, RUSTCODE_PERF_BUDGET_SCALE=<f64>, RUSTCODE_BINARY_BUDGET_MB=80, RUSTCODE_BIN=<path>, RUSTCODE_REQUIRE_RELEASE_BIN=1, RUSTCODE_PERF_SEARCH_FILES=100000");
            std::process::exit(0);
        } else {
            eprintln!("Unknown argument: {arg}");
            std::process::exit(2);
        }
    }

    let enforce_budgets = explicit_check || env_flag("RUSTCODE_ENFORCE_BUDGETS").unwrap_or(true);
    let require_release_bin = env_flag("RUSTCODE_REQUIRE_RELEASE_BIN").unwrap_or(false);
    CliOptions {
        enforce_budgets,
        json_out,
        require_release_bin,
    }
}

#[derive(Debug, Clone, Copy)]
struct MemSample {
    rss_bytes: Option<u64>,
    vm_size_bytes: Option<u64>,
}

impl MemSample {
    fn capture() -> Self {
        Self {
            rss_bytes: current_rss_bytes(),
            vm_size_bytes: current_vm_size_bytes(),
        }
    }

    fn format_mb(bytes: Option<u64>) -> String {
        match bytes {
            Some(val) => format!("{:.2} MB", val as f64 / BYTES_PER_MIB),
            None => "N/A".to_string(),
        }
    }

    fn format_rss_delta(current: Self, previous: Self) -> String {
        match (current.rss_bytes, previous.rss_bytes) {
            (Some(curr), Some(prev)) => {
                let delta_mb = (curr as f64 - prev as f64) / BYTES_PER_MIB;
                format!("{delta_mb:+.2} MB")
            }
            _ => "N/A".to_string(),
        }
    }
}

fn print_mem_stage(label: &str, current: MemSample, previous: MemSample) {
    println!(
        "{label:<37}: RSS = {:>10} | VmSize = {:>10} | Delta = {:>10}",
        MemSample::format_mb(current.rss_bytes),
        MemSample::format_mb(current.vm_size_bytes),
        MemSample::format_rss_delta(current, previous),
    );
}

fn parse_env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

fn generate_source_payload(ext: &str, target_bytes: usize, seed: usize) -> String {
    let snippet = match ext {
        "rs" => format!(
            "pub fn compute_metric_{seed}(x: usize) -> usize {{\n    let acc = x.saturating_mul(3).saturating_add(7);\n    acc ^ 0x55AA\n}}\n"
        ),
        "ts" => format!(
            "export function transformRecord_{seed}(value: number): number {{\n  return (value * 3 + 7) ^ 0x55;\n}}\n"
        ),
        "py" => format!(
            "def evaluate_entry_{seed}(value: int) -> int:\n    return (value * 3 + 7) ^ 0x55\n"
        ),
        "go" => format!(
            "func ComputeEntry{seed}(value int) int {{\n\treturn (value*3 + 7) ^ 0x55\n}}\n"
        ),
        _ => format!("{{\"entry\": {seed}, \"enabled\": true, \"weight\": 42}},\n"),
    };
    let repeats = (target_bytes / snippet.len()).max(1) + 1;
    let mut out = String::with_capacity(repeats * snippet.len());
    if ext == "json" {
        out.push_str("[\n");
    }
    for _ in 0..repeats {
        out.push_str(&snippet);
    }
    if ext == "json" {
        out.push_str("{\"entry\": 0, \"enabled\": false, \"weight\": 0}\n]\n");
    }
    out
}

fn release_rustcode_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(explicit) = std::env::var_os("RUSTCODE_BIN").filter(|v| !v.is_empty()) {
        candidates.push(PathBuf::from(explicit));
    }
    let exe_name = format!("rustcode{}", std::env::consts::EXE_SUFFIX);
    if let Ok(curr) = std::env::current_exe() {
        // Supports `<target>/release/<bin>`, `<target>/release/deps/<bin>`,
        // Cargo 1.100+ `<target>/release/build/<pkg>/<hash>/out/<bin>`, and
        // `<target>/<triple>/release/...`.
        for ancestor in curr.ancestors() {
            if ancestor.file_name() == Some(OsStr::new("release")) {
                candidates.push(ancestor.join(&exe_name));
            }
        }
    }
    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        candidates.push(PathBuf::from(target_dir).join("release").join(&exe_name));
    }
    candidates.push(PathBuf::from("target").join("release").join(&exe_name));
    // `cargo bench` sets CWD to `CARGO_MANIFEST_DIR` (`crates/rustcode-app`),
    // so also probe the workspace root's `target/release/<exe>`.
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("release")
            .join(&exe_name),
    );
    candidates
}

fn find_release_rustcode_binary() -> Option<PathBuf> {
    release_rustcode_candidates()
        .into_iter()
        .find(|p| p.is_file())
}

fn format_missing_release_bin_error(context: &str) -> String {
    let searched: Vec<String> = release_rustcode_candidates()
        .into_iter()
        .map(|p| p.display().to_string())
        .collect();
    format!(
        "RUSTCODE_REQUIRE_RELEASE_BIN=1 but release `rustcode` binary was not found {context} (set RUSTCODE_BIN or build --release; searched: [{}]).",
        searched.join(", ")
    )
}

fn bench_release_binary_size(
    report: &mut BudgetReport,
    require_release_bin: bool,
) -> Result<(), String> {
    let budget_mb = parse_binary_budget_mb()?;
    let Some(bin_path) = find_release_rustcode_binary() else {
        if require_release_bin {
            return Err(format_missing_release_bin_error("for size check"));
        }
        println!("Release binary size: release `rustcode` binary not found; skipping.");
        report.skip(
            PerfBudget::new("Release binary size (rustcode)", budget_mb, "MB"),
            "skipped (release rustcode binary not built)",
        );
        return Ok(());
    };

    let bytes = fs::metadata(&bin_path)
        .map_err(|e| format!("Failed to stat {}: {e}", bin_path.display()))?
        .len();
    let size_mb = bytes as f64 / BYTES_PER_MIB;
    println!(
        "Release binary size ({}): {size_mb:.2} MB ({bytes} bytes, budget: <= {budget_mb:.2} MB)",
        bin_path.display()
    );
    report.record_bytes_mb("Release binary size (rustcode)", budget_mb, Some(bytes));
    Ok(())
}

fn bench_cold_start_headless_and_idle_rss(report: &mut BudgetReport) {
    // 1 warm-up cycle outside timed samples
    {
        let ctx = RustCodeContext::new();
        let window = ctx.create_window();
        let mut surface = MockRenderSurface::new(1920.0, 1080.0);
        let scene = window.render(&mut surface);
        assert!(!scene.quads().is_empty());
    }

    const COLD_SAMPLES: usize = 5;
    let mut samples = Vec::with_capacity(COLD_SAMPLES);
    for _ in 0..COLD_SAMPLES {
        let start = Instant::now();
        let ctx = RustCodeContext::new();
        let window = ctx.create_window();
        let mut surface = MockRenderSurface::new(1920.0, 1080.0);
        let scene = window.render(&mut surface);
        assert!(!scene.quads().is_empty());
        samples.push(start.elapsed());
    }
    let stats = BenchmarkStats::new("Cold start (headless pipeline p95)", samples);
    stats.print();
    report.record_duration_ms(
        "Cold start (headless pipeline p95)",
        BUDGET_COLD_START_P95_MS,
        Some(stats.percentile(95.0)),
    );

    // Measure idle RSS immediately on a clean empty window before heavier fixtures run.
    let ctx = RustCodeContext::new();
    let window = ctx.create_window();
    let mut surface = MockRenderSurface::new(1920.0, 1080.0);
    let scene = window.render(&mut surface);
    assert!(!scene.quads().is_empty());
    let idle_rss = current_rss_bytes();
    drop(window);
    drop(ctx);
    drop(surface);
    report.record_bytes_mb("Idle RSS (empty window)", BUDGET_IDLE_RSS_MB, idle_rss);
}

fn bench_cold_start_real_binary(
    tmp_root: &Path,
    report: &mut BudgetReport,
    require_release_bin: bool,
) -> Result<(), String> {
    let Some(bin_path) = find_release_rustcode_binary() else {
        if require_release_bin {
            return Err(format_missing_release_bin_error("for cold-start timing"));
        }
        println!("Real-binary cold start: release `rustcode` binary not found; skipping.");
        report.skip(
            PerfBudget::new(
                "Cold start (real binary --headless p95)",
                BUDGET_COLD_START_P95_MS,
                "ms",
            ),
            "skipped (release rustcode binary not built)",
        );
        return Ok(());
    };

    let user_data_dir = tmp_root.join("cli_user_data");
    let extensions_dir = tmp_root.join("cli_extensions");
    fs::create_dir_all(&user_data_dir).expect("create isolated cli user-data dir");
    fs::create_dir_all(&extensions_dir).expect("create isolated cli extensions dir");

    // 1 warm-up spawn
    let warmup_status = Command::new(&bin_path)
        .arg("--headless")
        .arg("--user-data-dir")
        .arg(&user_data_dir)
        .arg("--extensions-dir")
        .arg(&extensions_dir)
        .arg("--disable-extensions")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("spawn release rustcode binary for warmup");
    assert!(
        warmup_status.success(),
        "warm-up `rustcode --headless` failed with {warmup_status}"
    );

    const RUNS: usize = 5;
    let mut samples = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let start = Instant::now();
        let status = Command::new(&bin_path)
            .arg("--headless")
            .arg("--user-data-dir")
            .arg(&user_data_dir)
            .arg("--extensions-dir")
            .arg(&extensions_dir)
            .arg("--disable-extensions")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("spawn release rustcode binary");
        let elapsed = start.elapsed();
        assert!(
            status.success(),
            "`rustcode --headless` failed with {status}"
        );
        samples.push(elapsed);
    }

    let stats = BenchmarkStats::new("Cold start (real binary --headless p95)", samples);
    stats.print();
    report.record_duration_ms(
        "Cold start (real binary --headless p95)",
        BUDGET_COLD_START_P95_MS,
        Some(stats.percentile(95.0)),
    );
    Ok(())
}

fn bench_rss_20_open_files(tmp_root: &Path, report: &mut BudgetReport) {
    let dir = tmp_root.join("open_20");
    fs::create_dir_all(&dir).expect("create open_20 dir");
    let exts = ["rs", "ts", "py", "go", "json"];

    let ctx = RustCodeContext::new();
    let mut window = ctx.create_window();
    window.view.workspace = Workspace::from_folder(dir.clone());
    let mut surface = MockRenderSurface::new(1920.0, 1080.0);

    for i in 0..20 {
        let ext = exts[i % exts.len()];
        let target_bytes = 55_000 + (i * 7_500);
        let content = generate_source_payload(ext, target_bytes, i);
        let file_name = format!("module_{i:02}.{ext}");
        let file_path = dir.join(&file_name);
        fs::write(&file_path, &content).expect("write mixed fixture file");
        let uri = path_to_file_uri(&file_path);
        let disk_text = fs::read_to_string(&file_path).expect("read mixed fixture file");
        window.open_file(&uri, &file_name, &disk_text, false);
    }

    assert_eq!(window.live_editor_count(), 20);
    let scene = window.render(&mut surface);
    assert!(!scene.quads().is_empty());

    let rss_20 = current_rss_bytes();
    drop(window);
    drop(ctx);
    drop(surface);
    report.record_bytes_mb(
        "RSS (20 open files, 50-200 KB)",
        BUDGET_ACTIVE_RSS_MB,
        rss_20,
    );
}

fn bench_memory_footprint_stress(report: &mut BudgetReport) {
    let stage1_mem = MemSample::capture();

    // --- Stage 2: 100,000 Lines in PieceTable ---
    let line_content =
        "    let formatted_output = compute_workspace_metrics(&context, buffer_id, true);\n";
    let mut buffer_text = String::with_capacity(line_content.len() * 100_000);
    for _ in 0..100_000 {
        buffer_text.push_str(line_content);
    }
    let piece_table = PieceTable::from_str(&buffer_text);
    assert_eq!(piece_table.line_count(), 100_001);
    assert_eq!(piece_table.len(), buffer_text.len());
    drop(buffer_text);

    let stage2_mem = MemSample::capture();
    print_mem_stage("Stage 2 [100K-Line PieceTable Buffer]", stage2_mem, stage1_mem);

    // --- Stage 3: 10,000 Edit Mutations + Undo Stack ---
    let mut editor = EditorView::from_str(
        "fn main() {\n    let mut sum = 0;\n    println!(\"Starting benchmark\");\n}\n",
    );
    for i in 0..10_000 {
        let mut s = String::with_capacity(1);
        s.push((b'a' + (i % 26) as u8) as char);
        editor.insert_text(&s);
        if i % 80 == 0 {
            editor.insert_text("\n");
        }
    }
    assert!(editor.text().len() > 10_000);

    let stage3_mem = MemSample::capture();
    print_mem_stage("Stage 3 [10,000 Edit Mutations]", stage3_mem, stage2_mem);

    // --- Stage 4: 10,000 Diagnostics in DiagnosticCollectionManager ---
    let diag_manager = DiagnosticCollectionManager::new();
    let mut total_diags = 0;
    for file_id in 0..100 {
        let uri = format!("file:///workspace/src/file_{file_id:03}.rs");
        let mut file_diags = Vec::with_capacity(100);
        for d in 0..100 {
            let severity = match d % 4 {
                0 => DiagnosticSeverity::Error,
                1 => DiagnosticSeverity::Warning,
                2 => DiagnosticSeverity::Information,
                _ => DiagnosticSeverity::Hint,
            };
            file_diags.push(LspDiagnostic {
                range: LspRange::new(
                    LspPosition::new(d as u32, 4),
                    LspPosition::new(d as u32, 18),
                ),
                severity: Some(severity),
                code: Some(DiagnosticCode::String(format!("lint_{d:04}"))),
                source: Some("rustcode-linter".to_string()),
                message: format!("Unresolved reference or lint issue #{d} in module"),
            });
            total_diags += 1;
        }
        diag_manager.set_diagnostics("rustcode-linter", &uri, file_diags);
    }
    assert_eq!(total_diags, 10_000);

    let stage4_mem = MemSample::capture();
    print_mem_stage("Stage 4 [10,000 LSP Diagnostics]", stage4_mem, stage3_mem);

    // Retain all allocations in scope until RSS has been sampled.
    drop((piece_table, editor, diag_manager));

    report.record_bytes_mb(
        "Memory footprint stress RSS (100K lines + 10K edits + 10K diags)",
        BUDGET_ACTIVE_RSS_MB,
        stage4_mem.rss_bytes,
    );
}

fn bench_keystroke_and_frame_pacing(tmp_root: &Path, report: &mut BudgetReport) {
    let dir = tmp_root.join("interactive_ws");
    fs::create_dir_all(&dir).expect("create interactive_ws dir");
    let main_path = dir.join("main.rs");
    let source = generate_source_payload("rs", 16 * 1024, 1);
    fs::write(&main_path, &source).expect("write main.rs");

    let ctx = RustCodeContext::new();
    let mut window = ctx.create_window();
    window.view.workspace = Workspace::from_folder(dir.clone());
    let uri = path_to_file_uri(&main_path);
    window.open_file(&uri, "main.rs", &source, false);
    window.view.focused_region = FocusedRegion::Editor;

    let bounds = Rect::from_xywh(0.0, 0.0, 1920.0, 1080.0);
    let mut surface = MockRenderSurface::new(1920.0, 1080.0);

    // Warm-up frames
    for _ in 0..20 {
        let _ = window.render(&mut surface);
        surface.clear();
    }

    // Frame pacing benchmark (full workbench 1920x1080)
    const FRAME_SAMPLES: usize = 200;
    let mut frame_samples = Vec::with_capacity(FRAME_SAMPLES);
    for _ in 0..FRAME_SAMPLES {
        surface.clear();
        let start = Instant::now();
        let scene = window.render(&mut surface);
        let elapsed = start.elapsed();
        assert!(!scene.quads().is_empty());
        frame_samples.push(elapsed);
    }
    let frame_stats = BenchmarkStats::new("Frame pacing (1920x1080 workbench)", frame_samples);
    frame_stats.print_with_ops();
    report.record_duration_ms(
        "Frame pacing (1920x1080 workbench p95)",
        BUDGET_FRAME_PACING_P95_MS,
        Some(frame_stats.percentile(95.0)),
    );

    // Scrolling a large file must also fit in a 120 FPS frame.
    let long_path = dir.join("long.rs");
    let long_source = generate_source_payload("rs", 200 * 1024, 2);
    fs::write(&long_path, &long_source).expect("write long.rs");
    let long_uri = path_to_file_uri(&long_path);
    window.open_file(&long_uri, "long.rs", &long_source, false);
    let mut scroll_samples = Vec::with_capacity(FRAME_SAMPLES);
    for i in 0..FRAME_SAMPLES {
        // Fifty frames one way, then fifty back.
        let delta = if (i / 50).is_multiple_of(2) { -120.0 } else { 120.0 };
        let ev = InputEvent::ScrollWheel(ScrollEvent::new(Point::new(960.0, 500.0), 0.0, delta));
        surface.clear();
        let start = Instant::now();
        let _ = window.dispatch_event(&ev, bounds);
        let scene = window.render(&mut surface);
        let elapsed = start.elapsed();
        assert!(!scene.quads().is_empty());
        scroll_samples.push(elapsed);
    }
    let scroll_stats = BenchmarkStats::new("Scroll frame (200 KB file)", scroll_samples);
    scroll_stats.print_with_ops();
    report.record_duration_ms(
        "Scroll frame (200 KB file p95)",
        BUDGET_FRAME_PACING_P95_MS,
        Some(scroll_stats.percentile(95.0)),
    );
    window.open_file(&uri, "main.rs", &source, false);

    // Keystroke latency warm-up + benchmark (dispatch key event + re-render workbench frame)
    for i in 0..20 {
        let ch = (b'a' + (i % 26) as u8) as char;
        let ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none()));
        window.dispatch_event(&ev, bounds);
        let _ = window.render(&mut surface);
        surface.clear();
    }

    const KEYSTROKE_SAMPLES: usize = 200;
    let mut keystroke_samples = Vec::with_capacity(KEYSTROKE_SAMPLES);
    for i in 0..KEYSTROKE_SAMPLES {
        let ch = if i % 64 == 63 {
            '\n'
        } else {
            (b'a' + (i % 26) as u8) as char
        };
        let ev = if ch == '\n' {
            InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()))
        } else {
            InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none()))
        };
        surface.clear();
        let start = Instant::now();
        let _ = window.dispatch_event(&ev, bounds);
        let scene = window.render(&mut surface);
        let elapsed = start.elapsed();
        assert!(!scene.quads().is_empty());
        keystroke_samples.push(elapsed);
    }

    let keystroke_stats = BenchmarkStats::new("Keystroke latency (edit + frame)", keystroke_samples);
    keystroke_stats.print_with_ops();
    report.record_duration_ms(
        "Keystroke latency (edit + frame p95)",
        BUDGET_KEYSTROKE_P95_MS,
        Some(keystroke_stats.percentile(95.0)),
    );
}

fn bench_open_1mb_file(tmp_root: &Path, report: &mut BudgetReport) {
    let dir = tmp_root.join("one_mb_ws");
    fs::create_dir_all(&dir).expect("create one_mb_ws dir");
    let file_path = dir.join("large_one_mb.rs");
    let payload = generate_source_payload("rs", 1024 * 1024, 99);
    assert!(payload.len() >= 1024 * 1024);
    fs::write(&file_path, &payload).expect("write 1MB fixture");
    let uri = path_to_file_uri(&file_path);

    let ctx = RustCodeContext::new();
    let mut window = ctx.create_window();
    window.view.workspace = Workspace::from_folder(dir.clone());
    let mut surface = MockRenderSurface::new(1920.0, 1080.0);

    // 3 warm-ups
    for _ in 0..3 {
        let text = fs::read_to_string(&file_path).expect("read 1MB fixture");
        window.open_file(&uri, "large_one_mb.rs", &text, false);
        let scene = window.render(&mut surface);
        assert!(!scene.quads().is_empty());
        let _ = ctx.commands.execute("workbench.action.closeEditorsInGroup", None);
        window.drain_pending_command_effects();
        surface.clear();
    }

    const SAMPLES: usize = 15;
    let mut samples = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let start = Instant::now();
        let text = fs::read_to_string(&file_path).expect("read 1MB fixture");
        window.open_file(&uri, "large_one_mb.rs", &text, false);
        let scene = window.render(&mut surface);
        let elapsed = start.elapsed();
        assert!(!scene.quads().is_empty());
        assert_eq!(window.live_editor_count(), 1);
        samples.push(elapsed);

        let _ = ctx.commands.execute("workbench.action.closeEditorsInGroup", None);
        window.drain_pending_command_effects();
        surface.clear();
    }

    let stats = BenchmarkStats::new("Open 1 MB file (disk -> ready -> render)", samples);
    stats.print();
    report.record_duration_ms(
        "Open 1 MB file (disk -> render p95)",
        BUDGET_OPEN_1MB_P95_MS,
        Some(stats.percentile(95.0)),
    );
}

fn bench_workspace_search_100k(tmp_root: &Path, report: &mut BudgetReport) {
    // Prevent macOS Spotlight (`mdworker`) from concurrently indexing the freshly
    // generated 100K-file temporary benchmark fixture during timed search runs.
    #[cfg(target_os = "macos")]
    let _ = fs::write(tmp_root.join(".metadata_never_index"), b"");

    let total_files = parse_env_usize("RUSTCODE_PERF_SEARCH_FILES", 100_000);
    let tree_root = tmp_root.join("search_tree");
    fs::create_dir_all(&tree_root).expect("create search_tree root");

    let num_dirs = total_files.div_ceil(1000).max(1);
    for d in 0..num_dirs {
        fs::create_dir_all(tree_root.join(format!("shard_{d:03}"))).expect("create shard dir");
    }

    let gen_start = Instant::now();
    for i in 0..total_files {
        let shard = i / 1000;
        let path = tree_root
            .join(format!("shard_{shard:03}"))
            .join(format!("file_{i:06}.rs"));
        let mut f = fs::File::create(&path).expect("create search fixture file");
        if i % 500 == 0 {
            writeln!(
                f,
                "pub fn hit_{i}() -> &'static str {{ \"RUSTCODE_PERF_NEEDLE_100K\" }}"
            )
            .expect("write needle file");
        } else {
            writeln!(f, "pub fn item_{i}(v: usize) -> usize {{ v + 1 }}")
                .expect("write fixture file");
        }
    }
    println!(
        "Generated {total_files} files across {num_dirs} shards in {:?}",
        gen_start.elapsed()
    );

    let folder = WorkspaceFolder::new(tree_root, Some("search_tree".to_string()), 0);
    let query = SearchQuery {
        query: "RUSTCODE_PERF_NEEDLE_100K".to_string(),
        max_results: 500,
        use_gitignore: false,
        ..Default::default()
    };

    // Warm up OS page cache, worker pool, and the stat-validated per-directory content cache
    // (`use_gitignore: false`). Record and print the uncached first pass so cold vs warm latency
    // remains visible in CI logs without changing the enforced budget threshold.
    let cold_start = Instant::now();
    let warm = try_search_text(std::slice::from_ref(&folder), &query).expect("warmup workspace search");
    let cold_elapsed = cold_start.elapsed();
    println!("Workspace search cold first pass ({total_files} files): {cold_elapsed:?}");
    if total_files > 0 {
        assert!(warm.total_matches > 0, "expected search matches in fixture");
    }

    const SEARCH_RUNS: usize = 5;
    let mut samples = Vec::with_capacity(SEARCH_RUNS);
    for _ in 0..SEARCH_RUNS {
        let start = Instant::now();
        let res = try_search_text(std::slice::from_ref(&folder), &query).expect("workspace search");
        let elapsed = start.elapsed();
        if total_files > 0 {
            assert_eq!(res.total_matches, warm.total_matches);
        }
        samples.push(elapsed);
    }

    let stats = BenchmarkStats::new("Workspace search (100K-file tree, warm cache)", samples);
    stats.print();
    report.record_duration_ms(
        format!("Workspace search ({total_files} files p95)"),
        BUDGET_WORKSPACE_SEARCH_100K_P95_MS,
        Some(stats.percentile(95.0)),
    );
}

fn run_all(opts: &CliOptions) -> Result<(), String> {
    println!("==========================================================================================");
    println!(
        " RustCode Benchmark: Performance Budget Enforcement (enforce={})",
        opts.enforce_budgets
    );
    println!("==========================================================================================");

    let tmp_dir = tempfile::tempdir().expect("create temp bench directory");
    let mut report = BudgetReport::new("perf_budgets");

    bench_cold_start_headless_and_idle_rss(&mut report);
    let mut fatal_err: Option<String> = None;
    if let Err(err) = bench_cold_start_real_binary(tmp_dir.path(), &mut report, opts.require_release_bin) {
        fatal_err = Some(err);
    }
    if fatal_err.is_none() {
        bench_rss_20_open_files(tmp_dir.path(), &mut report);
        bench_memory_footprint_stress(&mut report);
        bench_keystroke_and_frame_pacing(tmp_dir.path(), &mut report);
        bench_open_1mb_file(tmp_dir.path(), &mut report);
        bench_workspace_search_100k(tmp_dir.path(), &mut report);
        if let Err(err) = bench_release_binary_size(&mut report, opts.require_release_bin) {
            fatal_err = Some(err);
        }
    }

    if let Some(extra_json) = &opts.json_out {
        report
            .write_json_to(extra_json)
            .map_err(|e| format!("Failed to write JSON report to {}: {e}", extra_json.display()))?;
        println!("Wrote extra performance budget JSON: {}", extra_json.display());
    }

    let emit_res = report.emit_and_check();
    if let Some(err) = fatal_err {
        return Err(err);
    }
    match emit_res {
        Ok(()) => Ok(()),
        Err(err) if opts.enforce_budgets => Err(err),
        Err(err) => {
            eprintln!("WARN (RUSTCODE_ENFORCE_BUDGETS=0): {err}");
            Ok(())
        }
    }
}

fn main() {
    let opts = parse_cli_options();
    if let Err(err) = run_all(&opts) {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
