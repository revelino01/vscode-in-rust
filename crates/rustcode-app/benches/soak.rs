//! Phase 12 M1 Long-Session Soak & Resource Leak Check
//!
//! Runs a sustained multi-component session loop (default 2,000 iterations, overridable via
//! `RUSTCODE_SOAK_ITERATIONS`): opens/splits/closes editors, types and undoes keystrokes,
//! spawns/polls/closes terminals with `HeadlessPtyBackend`, queries quick-open and command palette,
//! toggles panels, renders frames, verifies live object counts return to baseline on every close
//! cycle, and enforces bounded RSS growth between first and last quarter after warm-up.

use rustcode_app::RustCodeContext;
use rustcode_platform::bench_support::{current_rss_bytes, BudgetReport, PerfBudget, BYTES_PER_MIB};
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::path_to_file_uri;
use rustcode_platform::render::{InputEvent, KeyCode, KeyEvent, MockRenderSurface, Rect};
use rustcode_terminal::{HeadlessPtyBackend, PtyBackend, PtySpawner};
use rustcode_workbench::{FocusedRegion, WorkbenchWindow, Workspace};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp soak directory");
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

struct HeadlessPtySpawner;

impl PtySpawner for HeadlessPtySpawner {
    fn spawn_pty(
        &self,
        _shell: Option<&str>,
        _cwd: &Path,
        _env: &BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> Result<Box<dyn PtyBackend>, String> {
        Ok(Box::new(HeadlessPtyBackend::new(rows, cols).with_echo(true)))
    }

    fn label(&self) -> Option<String> {
        Some("headless-soak".to_string())
    }
}

fn parse_iterations() -> usize {
    std::env::var("RUSTCODE_SOAK_ITERATIONS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(2_000)
}

fn run_cmd(ctx: &RustCodeContext, window: &mut WorkbenchWindow, cmd_id: &str) {
    let _ = ctx.commands.execute(cmd_id, None);
    window.drain_pending_command_effects();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResourceBaseline {
    editors: usize,
    docs: usize,
    groups: usize,
    tabs: usize,
    terminals: usize,
    term_tabs: usize,
    ext_disposables: usize,
    config_listeners: usize,
    commands: usize,
    window_sinks: usize,
    ctx_disposables: usize,
}

impl ResourceBaseline {
    fn capture(ctx: &RustCodeContext, window: &WorkbenchWindow) -> Self {
        Self {
            editors: window.live_editor_count(),
            docs: window.tracked_document_count(),
            groups: window.view.editor_area.group_count(),
            tabs: window.view.editor_area.tab_count(),
            terminals: window.live_terminal_count(),
            term_tabs: window.view.terminal_panel.manager.tab_count(),
            ext_disposables: window.extension_disposable_count(),
            config_listeners: window.config_listener_count(),
            commands: window.command_count(),
            window_sinks: ctx.window_sink_count(),
            ctx_disposables: ctx.disposable_count(),
        }
    }
}

fn exercise_cycle(
    ctx: &RustCodeContext,
    window: &mut WorkbenchWindow,
    surface: &mut MockRenderSurface,
    ws_dir: &Path,
    baseline: ResourceBaseline,
    iter: usize,
) {
    let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

    // 1. Open editor + split group
    let file_path = ws_dir.join(format!("soak_file_{iter}.rs"));
    let uri = path_to_file_uri(&file_path);
    window.open_file(
        &uri,
        &format!("soak_file_{iter}.rs"),
        "pub fn soak_step(v: usize) -> usize {\n    v.saturating_add(1)\n}\n",
        false,
    );
    run_cmd(ctx, window, "workbench.action.splitEditor");
    assert_eq!(window.view.editor_area.group_count(), baseline.groups + 1);

    // 2. Type keystrokes and undo
    window.view.focused_region = FocusedRegion::Editor;
    for ch in ['a', 'b'] {
        let ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none()));
        window.dispatch_event(&ev, bounds);
    }
    run_cmd(ctx, window, "undo");

    // 3. Create terminal with HeadlessPtyBackend, write/poll I/O, split, then kill both
    let term_id = window
        .view
        .terminal_panel
        .create_terminal(Some("soak"), None, Some(ws_dir.to_path_buf()));
    window
        .view
        .terminal_panel
        .manager
        .spawn_pty_for_terminal(&term_id, 24, 80)
        .expect("spawn headless PTY");
    if let Some(term) = window.view.terminal_panel.manager.terminal_mut(&term_id) {
        let _ = term.send_pty_str("echo soak\r");
        let _ = term.poll_pty();
    }
    run_cmd(ctx, window, "workbench.action.terminal.split");
    assert_eq!(window.live_terminal_count(), baseline.terminals + 2);
    run_cmd(ctx, window, "workbench.action.terminal.kill");
    run_cmd(ctx, window, "workbench.action.terminal.kill");

    // 4. Quick-open / command-palette query then close
    if iter.is_multiple_of(2) {
        run_cmd(ctx, window, "workbench.action.showCommands");
    } else {
        run_cmd(ctx, window, "workbench.action.quickOpen");
    }
    let query_ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('s'), Modifiers::none()));
    window.dispatch_event(&query_ev, bounds);
    let esc_ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));
    window.dispatch_event(&esc_ev, bounds);
    assert!(!window.view.is_command_palette_open);

    // 5. Toggle sidebar & terminal panels, render frames cleanly (clearing surface retention)
    run_cmd(ctx, window, "workbench.action.toggleSidebar");
    run_cmd(ctx, window, "workbench.action.terminal.toggleTerminal");
    let _ = window.render(surface);
    surface.clear();
    run_cmd(ctx, window, "workbench.action.terminal.toggleTerminal");
    run_cmd(ctx, window, "workbench.action.toggleSidebar");

    // 6. Close split groups and editors back to empty baseline
    while window.live_editor_count() > baseline.editors
        || window.view.editor_area.group_count() > baseline.groups
    {
        run_cmd(ctx, window, "workbench.action.closeEditorsInGroup");
    }

    // Drain headless RPC bridge notifications just like the production ext-host writer loop.
    let _ = ctx.language_bridge.rpc_bridge().drain_notifications();

    // 7. Verify all live resource counts match baseline after every close cycle
    let current = ResourceBaseline::capture(ctx, window);
    assert_eq!(
        current, baseline,
        "Resource count drift detected at soak iteration {iter}: {current:?} != {baseline:?}"
    );
}

fn quarter_mean_mb(samples: &[u64]) -> f64 {
    let sum: f64 = samples.iter().map(|&b| b as f64 / BYTES_PER_MIB).sum();
    sum / (samples.len().max(1) as f64)
}

fn run_soak() -> Result<(), String> {
    let iterations = parse_iterations();
    println!("==========================================================================================");
    println!(" RustCode Phase 12 M1 Soak Test ({iterations} iterations)");
    println!("==========================================================================================");

    let tmp_guard = TempDirGuard::new("rustcode-soak");
    for idx in 0..8 {
        let p = tmp_guard.path().join(format!("ws_file_{idx}.rs"));
        fs::write(&p, format!("pub fn sample_{idx}() -> usize {{ {idx} }}\n"))
            .expect("write soak workspace file");
    }

    let ctx = RustCodeContext::new();
    let mut window = ctx.create_window();
    window.view.workspace = Workspace::from_folder(tmp_guard.path().to_path_buf());
    window
        .view
        .terminal_panel
        .manager
        .set_pty_spawner(Some(Arc::new(HeadlessPtySpawner)));

    let mut surface = MockRenderSurface::new(1280.0, 800.0);
    let _ = window.render(&mut surface);
    surface.clear();

    let baseline = ResourceBaseline::capture(&ctx, &window);
    println!("Initial resource baseline: {baseline:?}");

    // Warm-up iterations so allocator arenas settle before Q1 RSS sampling.
    let warmup_iters = (iterations / 10).clamp(10, 100);
    for i in 0..warmup_iters {
        exercise_cycle(
            &ctx,
            &mut window,
            &mut surface,
            tmp_guard.path(),
            baseline,
            i,
        );
    }

    let sample_interval = (iterations / 40).max(1);
    let mut rss_samples: Vec<u64> = Vec::new();
    for i in 0..iterations {
        exercise_cycle(
            &ctx,
            &mut window,
            &mut surface,
            tmp_guard.path(),
            baseline,
            warmup_iters + i,
        );
        if i % sample_interval == 0 || i + 1 == iterations {
            if let Some(rss) = current_rss_bytes() {
                rss_samples.push(rss);
            }
        }
    }

    let mut report = BudgetReport::new("soak");
    report.record(
        PerfBudget::new("Soak live count drift", 0.0, "leaks"),
        Some(0.0),
    );

    if rss_samples.len() >= 4 {
        let quarter = (rss_samples.len() / 4).max(1);
        let q1_mb = quarter_mean_mb(&rss_samples[..quarter]);
        let q4_mb = quarter_mean_mb(&rss_samples[rss_samples.len() - quarter..]);
        let growth_mb = (q4_mb - q1_mb).max(0.0);
        let allowed_growth_mb = (q1_mb * 0.15).max(32.0);
        println!(
            "Soak RSS progression ({} samples): Q1 avg = {q1_mb:.2} MB | Q4 avg = {q4_mb:.2} MB | Growth = {growth_mb:.2} MB (Limit: <= {allowed_growth_mb:.2} MB)",
            rss_samples.len()
        );
        report.record(
            PerfBudget::new("Soak RSS growth (Q1 -> Q4)", allowed_growth_mb, "MB"),
            Some(growth_mb),
        );
    } else {
        report.skip(
            PerfBudget::new("Soak RSS growth (Q1 -> Q4)", 32.0, "MB"),
            "skipped (unsupported)",
        );
    }

    report.emit_and_check()
}

fn main() {
    if let Err(err) = run_soak() {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
