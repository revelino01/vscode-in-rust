//! Combined Editor Performance Benchmark (`editor_perf`)
//!
//! Runs both editor benchmark suites (or a single suite via optional positional filter
//! `latency` or `large_file`):
//! 1. PieceTable keystroke latency (typing, backspace, 20 KB paste, random 10K-line edits, queries)
//! 2. 100 MiB large-file PieceTable & virtualized `EditorView` viewport render + bracket matching

use parking_lot::RwLock;
use rustcode_editor::{EditorView, GrammarRegistry, MinimapRenderMode, PieceTable, Position};
use rustcode_platform::bench_support::{BenchmarkStats, BudgetReport};
use rustcode_platform::render::{FontMetrics, Rect, Scene, View, WorkbenchThemeStyles};
use rustcode_platform::theme::ThemeService;
use std::sync::Arc;
use std::time::Instant;

// Simple deterministic Pseudo-Random Number Generator (Xorshift64)
struct SimpleRng {
    state: u64,
}

impl SimpleRng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn gen_range(&mut self, min: usize, max: usize) -> usize {
        if min >= max {
            return min;
        }
        min + (self.next_u64() as usize % (max - min))
    }
}

fn run_latency_suite(report: &mut BudgetReport) {
    println!("=============================================================================================================");
    println!(" RustCode Benchmark: PieceTable Editor Keystroke Latency (Target: < 3 ms / keystroke)");
    println!("=============================================================================================================");

    // 1. Sequential Single-Character Typing (5,000 keystrokes)
    let mut table = PieceTable::new();
    const TYPING_KEYSTROKES: usize = 5_000;
    let mut typing_samples = Vec::with_capacity(TYPING_KEYSTROKES);

    for i in 0..TYPING_KEYSTROKES {
        let ch = if i % 60 == 59 { "\n" } else { "x" };
        let offset = table.len();
        let start = Instant::now();
        table.insert(offset, ch);
        typing_samples.push(start.elapsed());
    }
    assert_eq!(table.len(), TYPING_KEYSTROKES);

    let typing_stats = BenchmarkStats::new("1. Sequential Typing (5,000 keystrokes)", typing_samples);
    typing_stats.print_with_ops();

    // 2. Sequential Single-Character Backspace Deletion (1,000 keystrokes)
    const BACKSPACE_KEYSTROKES: usize = 1_000;
    let mut backspace_samples = Vec::with_capacity(BACKSPACE_KEYSTROKES);

    for _ in 0..BACKSPACE_KEYSTROKES {
        let offset = table.len() - 1;
        let start = Instant::now();
        let _ = table.delete(offset, 1);
        backspace_samples.push(start.elapsed());
    }
    assert_eq!(table.len(), TYPING_KEYSTROKES - BACKSPACE_KEYSTROKES);

    let backspace_stats =
        BenchmarkStats::new("2. Backspace Deletion (1,000 keystrokes)", backspace_samples);
    backspace_stats.print_with_ops();

    // 3. Chunk Paste (20 KB code block)
    const PASTE_SIZE: usize = 20 * 1024; // 20 KB
    let paste_chunk =
        "pub fn execute_operation() -> Result<Data, Error> {\n    let val = 42;\n    Ok(val)\n}\n"
            .repeat(PASTE_SIZE / 80);

    const PASTE_ITERATIONS: usize = 50;
    let mut paste_samples = Vec::with_capacity(PASTE_ITERATIONS);

    for _ in 0..PASTE_ITERATIONS {
        let mut t = PieceTable::from_str("fn main() {\n    // Paste destination\n}\n");
        let paste_offset = 15;
        let start = Instant::now();
        t.insert(paste_offset, &paste_chunk);
        paste_samples.push(start.elapsed());
        assert!(t.len() >= paste_chunk.len());
    }

    let paste_stats = BenchmarkStats::new("3. Chunk Paste (20 KB insertion)", paste_samples);
    paste_stats.print_with_ops();

    // 4. Random Edits Across 10,000 Lines
    let line_template =
        "    let entry = catalog.find_by_identifier(key_id, &mut query_cache)?;\n";
    let initial_content = line_template.repeat(10_000);
    let mut large_table = PieceTable::from_str(&initial_content);
    assert_eq!(large_table.line_count(), 10_001);

    let mut rng = SimpleRng::new(0xDEADBEEF_CAFE1234);
    const RANDOM_EDITS: usize = 2_000;
    let mut random_edit_samples = Vec::with_capacity(RANDOM_EDITS);

    for i in 0..RANDOM_EDITS {
        let current_len = large_table.len();
        let offset = rng.gen_range(0, current_len.saturating_sub(10));
        let start = Instant::now();

        if i % 2 == 0 {
            large_table.insert(offset, "/* edit */");
        } else {
            let del_len = rng.gen_range(1, 15);
            let _ = large_table.delete(offset, del_len);
        }

        random_edit_samples.push(start.elapsed());
    }

    let random_edit_stats =
        BenchmarkStats::new("4. Random Edits (2,000 ops on 10K lines)", random_edit_samples);
    random_edit_stats.print_with_ops();

    // 5. Line Index & Offset Translation Queries
    const QUERY_COUNT: usize = 5_000;
    let mut query_samples = Vec::with_capacity(QUERY_COUNT);
    let total_lines = large_table.line_count();

    for _ in 0..QUERY_COUNT {
        let line = rng.gen_range(0, total_lines);
        let start = Instant::now();
        let (l, col) = large_table.offset_to_position(line * 10);
        let _ = (l, col);
        query_samples.push(start.elapsed());
    }

    let query_stats = BenchmarkStats::new("5. Position/Offset Query (10K lines)", query_samples);
    query_stats.print_with_ops();

    report.record_duration_ms("Sequential typing mean", 3.0, Some(typing_stats.mean()));
    report.record_duration_ms(
        "Sequential typing p95",
        3.0,
        Some(typing_stats.percentile(95.0)),
    );
}

fn run_large_file_suite(report: &mut BudgetReport) {
    println!("=============================================================================================================");
    println!(" RustCode Benchmark: 100 MB Large-File PieceTable & Virtualized Viewport Render");
    println!("=============================================================================================================");

    let line =
        "pub fn compute_item(val: usize) -> usize { val.saturating_mul(3).saturating_add(1) }\n";
    let target_bytes: usize = 100 * 1024 * 1024;
    let repeat_count = target_bytes / line.len() + 1;
    let payload = line.repeat(repeat_count);
    assert!(payload.len() >= target_bytes);

    let load_start = Instant::now();
    let mut table = PieceTable::from_str(&payload);
    let load_elapsed = load_start.elapsed();
    let mib = payload.len() as f64 / (1024.0 * 1024.0);
    println!(
        "1. Load {:.2} MiB ({} lines) in {:?} ({:.1} MiB/s)",
        mib,
        table.line_count(),
        load_elapsed,
        mib / load_elapsed.as_secs_f64().max(1e-9)
    );
    drop(payload);

    // 2. 2,000 random position/offset queries across the entire 100+ MiB buffer
    let mut rng = SimpleRng::new(0x9E37_79B9_7F4A_7C15);
    const QUERIES: usize = 2_000;
    let mut query_samples = Vec::with_capacity(QUERIES);
    let total_len = table.len();
    for _ in 0..QUERIES {
        let raw_off = rng.gen_range(0, total_len.saturating_sub(1));
        let off = table.floor_char_boundary(raw_off);
        let start = Instant::now();
        let (l, c) = table.offset_to_position(off);
        let back = table.position_to_offset(l, c);
        query_samples.push(start.elapsed());
        assert_eq!(back, off);
    }
    let query_stats = BenchmarkStats::new("2. Random pos<->off (100+ MiB)", query_samples);
    query_stats.print_with_ops();

    // 3. 500 mid-file edits near 50 MiB offset
    const MID_EDITS: usize = 500;
    let mut edit_samples = Vec::with_capacity(MID_EDITS);
    let mid_base = table.floor_char_boundary(table.len() / 2);
    for i in 0..MID_EDITS {
        let start = Instant::now();
        if i % 2 == 0 {
            table.insert(mid_base, "x");
        } else {
            let _ = table.delete(mid_base, 1);
        }
        edit_samples.push(start.elapsed());
    }
    let edit_stats = BenchmarkStats::new("3. Mid-file 50 MiB edits (500 ops)", edit_samples);
    edit_stats.print_with_ops();

    // 4. Virtualized 1280x800 EditorView viewport render + minimap at line 500,000
    let buf = Arc::new(RwLock::new(table));
    let mut view = EditorView::new(buf).with_minimap(true);
    let registry = GrammarRegistry::new();
    view.set_language("rust", ThemeService::default_dark_theme(), &registry);
    view.set_minimap_render_mode(MinimapRenderMode::Characters);
    assert!(view.is_large_file());
    let max_line = view.buffer.read().line_count().saturating_sub(50);
    let target_line = 500_000usize.min(max_line);
    view.scroll_top = target_line as f32;
    view.set_primary_position(Position::new(target_line, 41)); // on `{`
    let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
    let theme = WorkbenchThemeStyles::dark_default();
    let font = FontMetrics::default_monospace();

    // 5 warm-up frames before sampling p95 virtualized frame pacing
    for _ in 0..5 {
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.glyph_runs().is_empty());
    }

    let mut render_samples = Vec::with_capacity(50);
    for _ in 0..50 {
        let mut scene = Scene::new();
        let start = Instant::now();
        view.render(bounds, &theme, &font, &mut scene);
        render_samples.push(start.elapsed());
        assert!(!scene.glyph_runs().is_empty());
    }
    let render_stats = BenchmarkStats::new(
        "4. Virtualized Viewport + Minimap Render (50 frames)",
        render_samples,
    );
    render_stats.print_with_ops();

    // 5. Full EditorView keystroke edit + matching_bracket_pair + refresh_merge_conflicts on 100 MiB
    let mut view_keystroke_samples = Vec::with_capacity(100);
    let mut bracket_samples = Vec::with_capacity(100);
    for i in 0..100 {
        view.set_primary_position(Position::new(target_line, 41));
        let b_start = Instant::now();
        let matched = view.matching_bracket_pair();
        bracket_samples.push(b_start.elapsed());
        assert!(matched.is_some());

        view.set_primary_position(Position::new(target_line, 43));
        let k_start = Instant::now();
        if i % 2 == 0 {
            view.insert_text("a");
        } else {
            view.delete_backwards();
        }
        view_keystroke_samples.push(k_start.elapsed());
    }
    let view_edit_stats = BenchmarkStats::new(
        "5a. EditorView Keystroke Edit + Merge Refresh (100 MiB)",
        view_keystroke_samples,
    );
    view_edit_stats.print_with_ops();
    let bracket_stats = BenchmarkStats::new(
        "5b. EditorView matching_bracket_pair (100 MiB)",
        bracket_samples,
    );
    bracket_stats.print_with_ops();

    report.record_duration_ms("Mid-file 50 MiB edit mean", 3.0, Some(edit_stats.mean()));
    report.record_duration_ms(
        "EditorView 100 MiB keystroke mean",
        5.0,
        Some(view_edit_stats.mean()),
    );
    report.record_duration_ms(
        "EditorView 100 MiB bracket match p95",
        5.0,
        Some(bracket_stats.percentile(95.0)),
    );
    report.record_duration_ms(
        "Virtualized large-file frame p95",
        8.33,
        Some(render_stats.percentile(95.0)),
    );
}

fn main() {
    let filter: Option<String> = std::env::args()
        .skip(1)
        .find(|arg| !arg.starts_with('-'))
        .map(|arg| arg.to_ascii_lowercase());

    let run_latency = match filter.as_deref() {
        None | Some("all") | Some("latency") | Some("editor_latency") => true,
        Some("large_file") | Some("large-file") => false,
        Some(other) => {
            eprintln!(
                "Unknown editor_perf filter '{other}'. Expected 'latency', 'large_file', or 'all'."
            );
            std::process::exit(2);
        }
    };
    let run_large_file = match filter.as_deref() {
        None | Some("all") | Some("large_file") | Some("large-file") => true,
        Some("latency") | Some("editor_latency") => false,
        Some(_) => unreachable!(),
    };

    let mut report = BudgetReport::new("editor_perf");
    if run_latency {
        run_latency_suite(&mut report);
    }
    if run_large_file {
        run_large_file_suite(&mut report);
    }

    if let Err(err) = report.emit_and_check() {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
