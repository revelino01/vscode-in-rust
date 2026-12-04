//! Phase 12 M1 Performance Budget Enforcement Benchmark
//!
//! Measures end-to-end RustCode workloads with warm-up iterations and p95 percentiles,
//! compares against target limits (optionally scaled by `RUSTCODE_PERF_BUDGET_SCALE`),
//! emits console + JSON + optional `$GITHUB_STEP_SUMMARY` reports, and exits non-zero
//! if any non-skipped budget fails.

use rustcode_app::RustCodeContext;
use rustcode_platform::bench_support::{current_rss_bytes, BenchmarkStats, BudgetReport, PerfBudget};
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::path_to_file_uri;
use rustcode_platform::render::{
    InputEvent, KeyCode, KeyEvent, MockRenderSurface, Point, Rect, ScrollEvent,
};
use rustcode_workbench::search::{try_search_text, SearchQuery};
use rustcode_workbench::{FocusedRegion, Workspace, WorkspaceFolder};
use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp bench directory");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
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

fn find_release_rustcode_binary() -> Option<PathBuf> {
    let exe_name = format!("rustcode{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = Vec::new();
    if let Ok(curr) = std::env::current_exe() {
        if let Some(deps_dir) = curr.parent() {
            if deps_dir.file_name() == Some(OsStr::new("deps")) {
                if let Some(profile_dir) = deps_dir.parent() {
                    if profile_dir.file_name() == Some(OsStr::new("release")) {
                        candidates.push(profile_dir.join(&exe_name));
                    }
                }
            } else if deps_dir.file_name() == Some(OsStr::new("release")) {
                candidates.push(deps_dir.join(&exe_name));
            }
        }
    }
    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        candidates.push(PathBuf::from(target_dir).join("release").join(&exe_name));
    }
    candidates.into_iter().find(|p| p.is_file())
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
        500.0,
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
    report.record_bytes_mb("Idle RSS (empty window)", 120.0, idle_rss);
}

fn bench_cold_start_real_binary(report: &mut BudgetReport) {
    let Some(bin_path) = find_release_rustcode_binary() else {
        println!("Real-binary cold start: release `rustcode` binary not found; skipping.");
        report.skip(
            PerfBudget::new("Cold start (real binary --headless p95)", 500.0, "ms"),
            "skipped (release rustcode binary not built)",
        );
        return;
    };

    // 1 warm-up spawn
    let warmup_status = Command::new(&bin_path)
        .arg("--headless")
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
        500.0,
        Some(stats.percentile(95.0)),
    );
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
    report.record_bytes_mb("RSS (20 open files, 50-200 KB)", 350.0, rss_20);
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
        8.33,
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
        8.33,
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
        3.0,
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
        50.0,
        Some(stats.percentile(95.0)),
    );
}

fn bench_workspace_search_100k(tmp_root: &Path, report: &mut BudgetReport) {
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

    // Warm up OS page cache + worker pool
    let warm = try_search_text(std::slice::from_ref(&folder), &query).expect("warmup workspace search");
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

    let stats = BenchmarkStats::new("Workspace search (100K-file tree)", samples);
    stats.print();
    report.record_duration_ms(
        format!("Workspace search ({total_files} files p95)"),
        1000.0,
        Some(stats.percentile(95.0)),
    );
}

fn run_all() -> Result<(), String> {
    println!("==========================================================================================");
    println!(" RustCode Phase 12 M1 Benchmark: Performance Budget Enforcement");
    println!("==========================================================================================");

    let tmp_guard = TempDirGuard::new("rustcode-perf-budgets");
    let mut report = BudgetReport::new("perf_budgets");

    bench_cold_start_headless_and_idle_rss(&mut report);
    bench_cold_start_real_binary(&mut report);
    bench_rss_20_open_files(tmp_guard.path(), &mut report);
    bench_keystroke_and_frame_pacing(tmp_guard.path(), &mut report);
    bench_open_1mb_file(tmp_guard.path(), &mut report);
    bench_workspace_search_100k(tmp_guard.path(), &mut report);

    report.emit_and_check()
}

fn main() {
    if let Err(err) = run_all() {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
