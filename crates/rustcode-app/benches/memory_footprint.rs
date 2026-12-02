//! Memory Footprint Performance Benchmark
//!
//! Measures real process RSS (`rustcode_platform::bench_support::current_rss_bytes`) across memory stages:
//! - Stage 1: Baseline empty application window (verifies < 120 MB target)
//! - Stage 2: 100K-line text buffer loaded into PieceTable
//! - Stage 3: 10,000 edit mutations with undo/redo stack retention
//! - Stage 4: 10,000 diagnostics published to DiagnosticCollectionManager
//! - Emits a BudgetReport (skipping cleanly if RSS is unsupported on the host OS)

use rustcode_app::RustCodeContext;
use rustcode_editor::{EditorView, PieceTable};
use rustcode_ext_host::DiagnosticCollectionManager;
use rustcode_platform::bench_support::{
    current_rss_bytes, current_vm_size_bytes, BudgetReport, BYTES_PER_MIB,
};
use rustcode_platform::render::MockRenderSurface;
use rustcode_protocols::lsp::{DiagnosticCode, DiagnosticSeverity, LspDiagnostic, LspPosition, LspRange};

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

fn print_stage(label: &str, current: MemSample, previous: MemSample) {
    println!(
        "{label:<37}: RSS = {:>10} | VmSize = {:>10} | Delta = {:>10}",
        MemSample::format_mb(current.rss_bytes),
        MemSample::format_mb(current.vm_size_bytes),
        MemSample::format_rss_delta(current, previous),
    );
}

fn main() {
    println!("==========================================================================================");
    println!(" RustCode Benchmark: Process Memory Footprint (Empty Window Target: < 120 MB)");
    println!("==========================================================================================");

    let initial_mem = MemSample::capture();
    println!(
        "Process Startup Baseline             : RSS = {:>10} | VmSize = {:>10}",
        MemSample::format_mb(initial_mem.rss_bytes),
        MemSample::format_mb(initial_mem.vm_size_bytes),
    );

    // --- Stage 1: Baseline Empty Window ---
    let ctx = RustCodeContext::new();
    let window = ctx.create_window();
    let mut surface = MockRenderSurface::new(1920.0, 1080.0);
    let scene = window.render(&mut surface);
    assert!(!scene.quads().is_empty());

    let stage1_mem = MemSample::capture();
    print_stage("Stage 1 [Empty Window Baseline]", stage1_mem, initial_mem);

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

    let stage2_mem = MemSample::capture();
    print_stage("Stage 2 [100K-Line PieceTable Buffer]", stage2_mem, stage1_mem);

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
    print_stage("Stage 3 [10,000 Edit Mutations]", stage3_mem, stage2_mem);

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
    print_stage("Stage 4 [10,000 LSP Diagnostics]", stage4_mem, stage3_mem);

    // Retain all allocations in scope so nothing is dropped prematurely before RSS checks.
    let _ = (ctx, window, surface, piece_table, editor, diag_manager);

    let mut report = BudgetReport::new("memory_footprint");
    report.record_bytes_mb("Idle RSS (empty window)", 120.0, stage1_mem.rss_bytes);
    report.record_bytes_mb("Memory footprint stage 4 RSS", 350.0, stage4_mem.rss_bytes);

    if let Err(err) = report.emit_and_check() {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
