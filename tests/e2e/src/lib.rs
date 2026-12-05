//! Shared helpers for the consolidated cross-crate E2E test suite (`tests/e2e/`).
#![allow(dead_code)]

use rustcode_app::runtime::{RuntimeLoop, RuntimeLoopConfig};
use rustcode_app::{RustCodeContext, WorkbenchWindow};
use rustcode_editor::EditorView;
use rustcode_ext_host::{
    ExtensionLoader, LanguageFeatureBridge, ProviderRegistry, RpcBridge,
};
use rustcode_platform::accessibility::AccessibilityTree;
use rustcode_platform::commands::CommandRegistry;
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::fs::{
    file_uri_to_path, is_file_uri, path_to_file_uri, paths_equivalent, FileSystemService,
};
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::render::{
    EventResult, InputEvent, KeyCode, KeyEvent, MockRenderSurface, MouseButton, MouseEvent,
    MouseMoveEvent, Point, Rect, Scene,
};
use rustcode_protocols::lsp::LspClientManager;
use rustcode_workbench::workspace::Workspace;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zip::write::SimpleFileOptions;

/// Returns the repository root (`.../vscode-in-rust`).
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("tests/e2e must sit two levels below repo root")
        .to_path_buf()
}

/// RAII temporary workspace directory backed by `tempfile::TempDir`.
pub struct TempWorkspace {
    dir: tempfile::TempDir,
}

impl TempWorkspace {
    pub fn new() -> Self {
        Self::with_prefix("rustcode_e2e")
    }

    pub fn with_prefix(prefix: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("{prefix}_"))
            .tempdir()
            .expect("failed to create temp workspace directory");
        Self { dir }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn mkdir_all(&self, rel: impl AsRef<Path>) -> PathBuf {
        let target = self.path().join(rel.as_ref());
        std::fs::create_dir_all(&target).expect("failed to create temp directory");
        target
    }

    pub fn write_file(&self, rel: impl AsRef<Path>, content: &str) -> PathBuf {
        let target = self.path().join(rel.as_ref());
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("failed to create parent directories");
        }
        std::fs::write(&target, content).expect("failed to write temp workspace file");
        target
    }

    pub fn write_bytes(&self, rel: impl AsRef<Path>, bytes: &[u8]) -> PathBuf {
        let target = self.path().join(rel.as_ref());
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("failed to create parent directories");
        }
        std::fs::write(&target, bytes).expect("failed to write temp workspace bytes");
        target
    }

    pub fn read_file(&self, rel: impl AsRef<Path>) -> String {
        let target = self.path().join(rel.as_ref());
        std::fs::read_to_string(&target).expect("failed to read temp workspace file")
    }

    pub fn exists(&self, rel: impl AsRef<Path>) -> bool {
        self.path().join(rel.as_ref()).exists()
    }

    pub fn file_uri(&self, rel: impl AsRef<Path>) -> String {
        path_to_file_uri(&self.path().join(rel.as_ref()))
    }
}

impl Default for TempWorkspace {
    fn default() -> Self {
        Self::new()
    }
}

/// Opaque-box E2E test driver wrapping `RustCodeContext`, `WorkbenchWindow`,
/// `MockRenderSurface`, and viewport `Rect` bounds (default `1024.0 x 768.0`).
pub struct E2eWindow {
    pub app: RustCodeContext,
    pub window: WorkbenchWindow,
    pub surface: MockRenderSurface,
    pub bounds: Rect,
}

impl E2eWindow {
    pub fn new() -> Self {
        let app = RustCodeContext::new();
        let window = app.create_window();
        let surface = MockRenderSurface::new(1024.0, 768.0);
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        Self {
            app,
            window,
            surface,
            bounds,
        }
    }

    pub fn with_temp_workspace(ws: &TempWorkspace) -> Self {
        let mut win = Self::new();
        win.window.view.workspace = Workspace::from_folder(ws.path().to_path_buf());
        win.window
            .view
            .explorer
            .model
            .sync_from_workspace(&win.window.view.workspace);
        win.window
            .view
            .explorer
            .model
            .expanded_paths
            .insert(ws.path().to_path_buf());
        win.window.sync_configuration();
        win
    }

    fn resolve_path(&self, rel_path: impl AsRef<Path>) -> PathBuf {
        let p = rel_path.as_ref();
        if p.is_absolute() {
            p.to_path_buf()
        } else if let Some(folder) = self.window.view.workspace.folders().first() {
            folder.path.join(p)
        } else {
            p.to_path_buf()
        }
    }

    pub fn open_file_from_disk(&mut self, rel_path: impl AsRef<Path>) -> String {
        let full_path = self.resolve_path(rel_path);
        let content =
            std::fs::read_to_string(&full_path).expect("failed to read file from disk");
        let uri = path_to_file_uri(&full_path);
        let title = full_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "untitled".to_string());
        self.window.open_file(&uri, &title, &content, false);
        uri
    }

    pub fn dispatch_key(
        &mut self,
        key: KeyCode,
        modifiers: Modifiers,
        text: Option<&str>,
    ) -> EventResult {
        let mut event = KeyEvent::new(key, modifiers);
        if let Some(t) = text {
            event = event.with_text(t.to_string());
        }
        self.window
            .dispatch_event(&InputEvent::KeyDown(event), self.bounds)
    }

    pub fn dispatch_ctrl_char(&mut self, ch: char) -> EventResult {
        self.dispatch_key(
            KeyCode::Char(ch),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
            None,
        )
    }

    pub fn dispatch_ctrl_shift_char(&mut self, ch: char) -> bool {
        self.dispatch_key(
            KeyCode::Char(ch),
            Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
                meta: false,
            },
            None,
        )
        .is_consumed()
    }

    pub fn dispatch_shift_key(&mut self, key: KeyCode) -> bool {
        self.dispatch_key(
            key,
            Modifiers {
                ctrl: false,
                shift: true,
                alt: false,
                meta: false,
            },
            None,
        )
        .is_consumed()
    }

    pub fn trigger_sync(&mut self) {
        self.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    }

    pub fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            match ch {
                '\n' => {
                    self.dispatch_key(KeyCode::Enter, Modifiers::none(), Some("\n"));
                }
                '\t' => {
                    self.dispatch_key(KeyCode::Tab, Modifiers::none(), Some("\t"));
                }
                _ => {
                    let mut buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut buf);
                    self.dispatch_key(KeyCode::Char(ch), Modifiers::none(), Some(s));
                }
            }
        }
    }

    pub fn click(&mut self, point: Point) -> EventResult {
        let down = self.window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(point, MouseButton::Left)),
            self.bounds,
        );
        let up = self.window.dispatch_event(
            &InputEvent::MouseUp(MouseEvent::new(point, MouseButton::Left)),
            self.bounds,
        );
        if down.is_consumed() || up.is_consumed() {
            EventResult::Consumed
        } else {
            EventResult::Ignored
        }
    }

    pub fn right_click(&mut self, point: Point) -> EventResult {
        self.window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(point, MouseButton::Right)),
            self.bounds,
        )
    }

    pub fn render(&mut self) -> Scene {
        self.window.render(&mut self.surface)
    }

    pub fn accessibility_tree(&self) -> AccessibilityTree {
        self.window.accessibility_tree(self.bounds)
    }

    pub fn click_scene_text(&mut self, needle: &str) -> bool {
        let scene = self.render();
        let target_center = scene
            .glyph_runs()
            .into_iter()
            .rev()
            .find(|g| g.text.contains(needle))
            .map(|g| {
                Point::new(
                    g.bounds.min_x() + g.bounds.width() * 0.5,
                    g.bounds.min_y() + g.bounds.height() * 0.5,
                )
            });
        if let Some(center) = target_center {
            self.click(center);
            true
        } else {
            false
        }
    }

    pub fn click_a11y_node(&mut self, id_or_name: &str) -> bool {
        let tree = self.accessibility_tree();
        let found_bounds = if let Some(node) = tree.find_by_id(id_or_name) {
            Some(node.bounds)
        } else {
            let flat = tree.to_flat_list();
            let is_overlay = |n: &&&rustcode_platform::accessibility::AccessibleNode| {
                n.id.starts_with("notifications.")
                    || n.id.starts_with("prompt.")
                    || n.id.starts_with("workbench.commandPalette")
                    || n.id.starts_with("commandPalette.")
            };
            let overlay_match = flat
                .iter()
                .rev()
                .filter(is_overlay)
                .find(|n| n.name == id_or_name)
                .or_else(|| {
                    flat.iter()
                        .rev()
                        .filter(is_overlay)
                        .find(|n| n.name.contains(id_or_name))
                })
                .map(|n| n.bounds);
            let sidebar_match = if overlay_match.is_none()
                && self.window.view.focused_region
                    == rustcode_workbench::workbench_view::FocusedRegion::Sidebar
            {
                tree.find_by_id("workbench.sidebar").and_then(|sidebar| {
                    fn collect<'a>(
                        n: &'a rustcode_platform::accessibility::AccessibleNode,
                        out: &mut Vec<&'a rustcode_platform::accessibility::AccessibleNode>,
                    ) {
                        out.push(n);
                        for c in &n.children {
                            collect(c, out);
                        }
                    }
                    let mut s_flat = Vec::new();
                    collect(sidebar, &mut s_flat);
                    s_flat
                        .iter()
                        .rev()
                        .find(|n| n.name == id_or_name)
                        .or_else(|| s_flat.iter().rev().find(|n| n.name.contains(id_or_name)))
                        .map(|n| n.bounds)
                })
            } else {
                None
            };
            overlay_match.or(sidebar_match).or_else(|| {
                flat.iter()
                    .rev()
                    .find(|n| n.name == id_or_name)
                    .or_else(|| flat.iter().rev().find(|n| n.name.contains(id_or_name)))
                    .map(|n| n.bounds)
            })
        };
        if let Some(b) = found_bounds {
            let center = Point::new(b.min_x() + b.width() * 0.5, b.min_y() + b.height() * 0.5);
            self.click(center);
            true
        } else {
            false
        }
    }

    pub fn active_editor(&self) -> Option<&EditorView> {
        let gid = self.window.view.editor_area.model.active_group_id();
        let uri = self
            .window
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.as_str())?;
        self.window.view.editor_area.editor_for_group(gid, uri)
    }

    pub fn active_editor_text(&self) -> Option<String> {
        self.active_editor().map(EditorView::text)
    }

    pub fn read_doc(&self, path: impl AsRef<Path>) -> Option<String> {
        let raw = path.as_ref().to_string_lossy();
        if let Some(ed) = self.window.view.editor_area.any_editor_for_uri(&raw) {
            return Some(ed.text());
        }

        let target_path = if is_file_uri(&raw) {
            file_uri_to_path(&raw)
        } else {
            self.resolve_path(path.as_ref())
        };

        let uri = path_to_file_uri(&target_path);
        if let Some(ed) = self.window.view.editor_area.any_editor_for_uri(&uri) {
            return Some(ed.text());
        }

        for (open_uri, ed) in &self.window.view.editor_area.editors {
            let open_path = if is_file_uri(open_uri) {
                file_uri_to_path(open_uri)
            } else {
                PathBuf::from(open_uri)
            };
            if paths_equivalent(&open_path, &target_path) {
                return Some(ed.text());
            }
        }
        None
    }
}

impl Default for E2eWindow {
    fn default() -> Self {
        Self::new()
    }
}

pub fn create_test_window() -> (RustCodeContext, WorkbenchWindow) {
    let ctx = RustCodeContext::new();
    let win = ctx.create_window();
    (ctx, win)
}

pub fn render_window_scene(win: &WorkbenchWindow, width: f32, height: f32) -> Scene {
    let mut surface = MockRenderSurface::new(width, height);
    win.render(&mut surface)
}

pub fn key_down(key: KeyCode, modifiers: Modifiers) -> InputEvent {
    InputEvent::KeyDown(KeyEvent::new(key, modifiers))
}

pub fn mouse_down(pos: Point, button: MouseButton) -> InputEvent {
    InputEvent::MouseDown(MouseEvent::new(pos, button))
}

pub fn mouse_move(pos: Point) -> InputEvent {
    InputEvent::MouseMove(MouseMoveEvent { position: pos })
}

pub fn mouse_up(pos: Point, button: MouseButton) -> InputEvent {
    InputEvent::MouseUp(MouseEvent::new(pos, button))
}

pub fn dispatch(win: &mut WorkbenchWindow, event: &InputEvent, bounds: Rect) -> EventResult {
    win.dispatch_event(event, bounds)
}

pub fn exec_cmd(ctx: &RustCodeContext, win: &mut WorkbenchWindow, cmd_id: &str) {
    ctx.commands
        .execute(cmd_id, None)
        .unwrap_or_else(|e| panic!("command {cmd_id} failed: {e}"));
    win.sync_all();
}

/// A headless window + runtime loop (extensions disabled).
pub fn headless_window() -> (RustCodeContext, WorkbenchWindow, RuntimeLoop) {
    let ctx = RustCodeContext::new();
    let window = ctx.create_window();
    let rt_loop = RuntimeLoop::new(RuntimeLoopConfig {
        disable_extensions: true,
        spawn_ext_host_on_startup: false,
        ..Default::default()
    })
    .expect("runtime loop");
    (ctx, window, rt_loop)
}

/// Tick `rt_loop` until `done` returns true or `timeout` elapses.
pub fn tick_until(
    rt_loop: &mut RuntimeLoop,
    window: &mut WorkbenchWindow,
    timeout: Duration,
    mut done: impl FnMut(&RuntimeLoop, &WorkbenchWindow) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        rt_loop.tick(window);
        if done(rt_loop, window) {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Builds a `LanguageFeatureBridge` + `RpcBridge` wired with `ConfigurationService`,
/// `CommandRegistry`, `FileSystemService`, `ExtensionLoader`, and `fs_root`.
pub fn create_bridge_with_root(root: &Path) -> (Arc<LanguageFeatureBridge>, Arc<RpcBridge>) {
    let provider_registry = Arc::new(ProviderRegistry::new());
    let rpc_bridge = Arc::new(RpcBridge::new());
    let lsp_manager = Arc::new(LspClientManager::new());
    let config = ConfigurationService::new();
    let commands = CommandRegistry::new();
    let fs_service = Arc::new(FileSystemService::new());
    let loader = ExtensionLoader::new();

    let bridge = Arc::new(
        LanguageFeatureBridge::new(provider_registry, Arc::clone(&rpc_bridge), lsp_manager)
            .with_configuration_service(config)
            .with_command_registry(commands)
            .with_file_system_service(fs_service)
            .with_extension_loader(&loader)
            .with_fs_root(root),
    );
    (bridge, rpc_bridge)
}

/// Copies the `treeview_ext` test fixture manifest into `ws` and loads it.
pub fn setup_treeview_ext(ws: &TempWorkspace) -> ExtensionLoader {
    let fixture_manifest = std::fs::read_to_string(
        repo_root().join("crates/rustcode-ext-host/tests/fixtures/extensions/treeview_ext/package.json"),
    )
    .expect("treeview_ext fixture missing");
    let ext_dir = ws.path().join(".ext/treeview_ext");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(ext_dir.join("package.json"), fixture_manifest).unwrap();

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).expect("load treeview_ext");
    loader
}

/// Runs a Node.js script (inline JS via `-e`, or a `.js` file path if it exists under `cwd`).
pub fn run_node_script(script: &str, cwd: &Path) -> Output {
    let mut cmd = Command::new("node");
    let is_script_file =
        !script.contains('\n') && script.ends_with(".js") && cwd.join(script).is_file();
    if is_script_file {
        cmd.arg(script);
    } else {
        cmd.arg("-e").arg(script);
    }
    cmd.current_dir(cwd)
        .output()
        .expect("failed to execute node script")
}

pub fn tool_available(program: &str, arg: &str) -> bool {
    Command::new(program)
        .arg(arg)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn node_available() -> bool {
    tool_available("node", "--version")
}

pub fn git_available() -> bool {
    tool_available("git", "--version")
}

/// Run git in `dir` with deterministic author/committer identity, panicking with stderr on failure.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "RustCode E2E")
        .env("GIT_AUTHOR_EMAIL", "e2e@rustcode.invalid")
        .env("GIT_COMMITTER_NAME", "RustCode E2E")
        .env("GIT_COMMITTER_EMAIL", "e2e@rustcode.invalid")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// Initializes a real `git` repository on branch `main` with deterministic local config.
pub fn init_git_repo(dir: &Path) {
    let init = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir)
        .output();
    match init {
        Ok(out) if out.status.success() => {}
        _ => {
            let fallback = Command::new("git")
                .args(["init", "-q"])
                .current_dir(dir)
                .output()
                .expect("git init failed");
            assert!(
                fallback.status.success(),
                "git init failed: {}",
                String::from_utf8_lossy(&fallback.stderr)
            );
            let _ = Command::new("git")
                .args(["checkout", "-q", "-b", "main"])
                .current_dir(dir)
                .output();
        }
    }

    for args in [
        ["config", "user.name", "RustCode E2E"],
        ["config", "user.email", "e2e@rustcode.invalid"],
        ["config", "core.autocrlf", "false"],
        ["config", "commit.gpgsign", "false"],
    ] {
        git(dir, &args);
    }
}

/// Shell command line that prints `text` on its own line (cross-platform).
pub fn echo_command(text: &str) -> String {
    if cfg!(windows) {
        // `echo(` avoids `cmd.exe`'s special handling of empty strings, `on`/`off`, `/?`, and leading spaces.
        let mut out = String::from("echo(");
        let mut in_quotes = false;
        for ch in text.chars() {
            if ch == '"' {
                in_quotes = !in_quotes;
            } else if !in_quotes && matches!(ch, '^' | '&' | '|' | '<' | '>' | '(' | ')') {
                out.push('^');
            }
            out.push(ch);
        }
        out
    } else {
        format!("printf '%s\\n' '{}'", text.replace('\'', "'\\''"))
    }
}

/// Writes an unpacked VS Code extension bundle (`package.json` + arbitrary assets/JS files).
pub fn write_unpacked_extension(
    extensions_root: &Path,
    dir_name: &str,
    manifest: Value,
    files: &[(&str, &str)],
) -> PathBuf {
    let ext_dir = extensions_root.join(dir_name);
    std::fs::create_dir_all(&ext_dir).expect("failed to create extension dir");
    std::fs::write(
        ext_dir.join("package.json"),
        serde_json::to_string_pretty(&manifest).expect("manifest json"),
    )
    .expect("failed to write extension package.json");
    for (rel, content) in files {
        let target = ext_dir.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("failed to create extension subdir");
        }
        std::fs::write(&target, content).expect("failed to write extension file");
    }
    ext_dir
}

/// Writes a real Node.js stdio JSON-RPC LSP server script supporting `Content-Length` framing,
/// `initialize`, `didOpen`/`didChange` diagnostics (triggering on `"ERROR_TOKEN"`),
/// `hover`, `definition` (cross-file to `def_target_uri`), `completion`, and `formatting`.
pub fn write_mock_lsp_server(
    dir: &Path,
    filename: &str,
    def_target_uri: &str,
    formatted_text: &str,
) -> PathBuf {
    let script_path = dir.join(filename);
    let def_uri_json = serde_json::to_string(def_target_uri).unwrap();
    let fmt_text_json = serde_json::to_string(formatted_text).unwrap();

    let script = format!(
        r#"'use strict';
const DEF_TARGET_URI = {def_uri_json};
const FORMATTED_TEXT = {fmt_text_json};
const docs = new Map();
let buf = Buffer.alloc(0);

function send(msg) {{
  const body = Buffer.from(JSON.stringify(msg), 'utf8');
  const header = Buffer.from('Content-Length: ' + body.length + '\r\n\r\n', 'ascii');
  process.stdout.write(Buffer.concat([header, body]));
}}

function publishDiags(uri, text) {{
  const diagnostics = [];
  const lines = text.split(/\r?\n/);
  for (let lineIdx = 0; lineIdx < lines.length; lineIdx++) {{
    const line = lines[lineIdx];
    const byteIdx = line.indexOf('ERROR_TOKEN');
    if (byteIdx !== -1) {{
      const utf16Start = line.slice(0, byteIdx).length;
      const utf16End = utf16Start + 'ERROR_TOKEN'.length;
      diagnostics.push({{
        range: {{
          start: {{ line: lineIdx, character: utf16Start }},
          end: {{ line: lineIdx, character: utf16End }}
        }},
        severity: 1,
        source: 'rust-analyzer-mock',
        message: 'unresolved ERROR_TOKEN'
      }});
    }}
  }}
  send({{
    jsonrpc: '2.0',
    method: 'textDocument/publishDiagnostics',
    params: {{ uri, diagnostics }}
  }});
}}

function handleMessage(msg) {{
  const method = msg.method;
  const id = msg.id;
  const params = msg.params || {{}};

  if (method === 'initialize') {{
    send({{
      jsonrpc: '2.0',
      id,
      result: {{
        capabilities: {{
          textDocumentSync: 1,
          hoverProvider: true,
          definitionProvider: true,
          completionProvider: {{ triggerCharacters: ['.', ':'] }},
          documentFormattingProvider: true,
          positionEncoding: 'utf-16'
        }}
      }}
    }});
    return;
  }}

  if (method === 'textDocument/didOpen') {{
    const td = params.textDocument || {{}};
    docs.set(td.uri, td.text || '');
    publishDiags(td.uri, td.text || '');
    return;
  }}

  if (method === 'textDocument/didChange') {{
    const td = params.textDocument || {{}};
    const changes = params.contentChanges || [];
    if (changes.length > 0 && typeof changes[changes.length - 1].text === 'string') {{
      const next = changes[changes.length - 1].text;
      docs.set(td.uri, next);
      publishDiags(td.uri, next);
    }}
    return;
  }}

  if (method === 'textDocument/hover') {{
    const pos = params.position || {{ line: 0, character: 0 }};
    send({{
      jsonrpc: '2.0',
      id,
      result: {{
        contents: {{
          kind: 'markdown',
          value: '```rust\npub fn target_symbol() // at ' + pos.line + ':' + pos.character + '\n```'
        }}
      }}
    }});
    return;
  }}

  if (method === 'textDocument/definition') {{
    send({{
      jsonrpc: '2.0',
      id,
      result: {{
        uri: DEF_TARGET_URI,
        range: {{
          start: {{ line: 1, character: 7 }},
          end: {{ line: 1, character: 20 }}
        }}
      }}
    }});
    return;
  }}

  if (method === 'textDocument/completion') {{
    send({{
      jsonrpc: '2.0',
      id,
      result: [
        {{ label: 'target_symbol', kind: 3, detail: 'pub fn target_symbol()' }},
        {{ label: 'lsp_helper_fn', kind: 3, detail: 'pub fn lsp_helper_fn()' }}
      ]
    }});
    return;
  }}

  if (method === 'textDocument/formatting') {{
    const uri = params.textDocument && params.textDocument.uri;
    const current = (uri && docs.get(uri)) || '';
    const lines = current.split('\n');
    const endLine = Math.max(0, lines.length - 1);
    const endChar = lines[endLine] ? lines[endLine].length : 0;
    send({{
      jsonrpc: '2.0',
      id,
      result: [
        {{
          range: {{
            start: {{ line: 0, character: 0 }},
            end: {{ line: endLine, character: endChar }}
          }},
          newText: FORMATTED_TEXT
        }}
      ]
    }});
    return;
  }}

  if (method === 'shutdown') {{
    send({{ jsonrpc: '2.0', id, result: null }});
    return;
  }}

  if (method === 'exit') {{
    process.exit(0);
  }}

  if (id !== undefined) {{
    send({{ jsonrpc: '2.0', id, result: null }});
  }}
}}

process.stdin.on('data', (chunk) => {{
  buf = Buffer.concat([buf, chunk]);
  while (true) {{
    const headerEnd = buf.indexOf('\r\n\r\n');
    if (headerEnd === -1) break;
    const header = buf.slice(0, headerEnd).toString('ascii');
    const m = /content-length:\s*(\d+)/i.exec(header);
    if (!m) {{
      buf = buf.slice(headerEnd + 4);
      continue;
    }}
    const len = parseInt(m[1], 10);
    const bodyStart = headerEnd + 4;
    if (buf.length < bodyStart + len) break;
    const body = buf.slice(bodyStart, bodyStart + len).toString('utf8');
    buf = buf.slice(bodyStart + len);
    try {{
      handleMessage(JSON.parse(body));
    }} catch (_) {{}}
  }}
}});
"#
    );

    std::fs::write(&script_path, script).expect("failed to write mock LSP server");
    script_path
}

/// Writes a real Node.js stdio DAP adapter script supporting `Content-Length` framing,
/// `initialize`, `launch`, `setBreakpoints`, `configurationDone` -> `stopped`,
/// `threads`, `stackTrace`, `scopes`, `variables`, `evaluate`, `next`, `continue`, `disconnect`.
pub fn write_mock_dap_adapter(dir: &Path, filename: &str, source_path: &Path) -> PathBuf {
    let script_path = dir.join(filename);
    let source_path_json =
        serde_json::to_string(&source_path.to_string_lossy().into_owned()).unwrap();
    let source_name_json = serde_json::to_string(
        &source_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "main.rs".to_string()),
    )
    .unwrap();

    let script = format!(
        r#"'use strict';
const SOURCE_PATH = {source_path_json};
const SOURCE_NAME = {source_name_json};
let seq = 1;
let counterVal = 42;
let currentLine = 2;
let buf = Buffer.alloc(0);

function send(msg) {{
  const payload = Object.assign({{ seq: seq++ }}, msg);
  const body = Buffer.from(JSON.stringify(payload), 'utf8');
  const header = Buffer.from('Content-Length: ' + body.length + '\r\n\r\n', 'ascii');
  process.stdout.write(Buffer.concat([header, body]));
}}

function sendResp(req, body) {{
  send({{
    type: 'response',
    request_seq: req.seq,
    success: true,
    command: req.command,
    body: body || {{}}
  }});
}}

function handleRequest(req) {{
  const cmd = req.command;
  if (cmd === 'initialize') {{
    sendResp(req, {{
      supportsConfigurationDoneRequest: true,
      supportsEvaluateForHovers: true
    }});
    send({{ type: 'event', event: 'initialized' }});
    return;
  }}
  if (cmd === 'setBreakpoints') {{
    const bps = (req.arguments && req.arguments.breakpoints) || [];
    sendResp(req, {{
      breakpoints: bps.map((bp, i) => ({{ id: i + 1, verified: true, line: bp.line }}))
    }});
    return;
  }}
  if (cmd === 'configurationDone') {{
    sendResp(req, {{}});
    send({{
      type: 'event',
      event: 'stopped',
      body: {{ reason: 'breakpoint', threadId: 1 }}
    }});
    return;
  }}
  if (cmd === 'threads') {{
    sendResp(req, {{ threads: [{{ id: 1, name: 'main' }}] }});
    return;
  }}
  if (cmd === 'stackTrace') {{
    sendResp(req, {{
      stackFrames: [{{
        id: 100,
        name: 'main',
        source: {{ name: SOURCE_NAME, path: SOURCE_PATH }},
        line: currentLine,
        column: 5
      }}],
      totalFrames: 1
    }});
    return;
  }}
  if (cmd === 'scopes') {{
    sendResp(req, {{
      scopes: [{{ name: 'Locals', variablesReference: 200, expensive: false }}]
    }});
    return;
  }}
  if (cmd === 'variables') {{
    sendResp(req, {{
      variables: [{{
        name: 'counter',
        value: String(counterVal),
        type: 'i32',
        variablesReference: 0
      }}]
    }});
    return;
  }}
  if (cmd === 'evaluate') {{
    const expr = (req.arguments && req.arguments.expression) || '';
    const result = expr === 'counter + 1' ? String(counterVal + 1) : String(counterVal);
    sendResp(req, {{ result, type: 'i32', variablesReference: 0 }});
    return;
  }}
  if (cmd === 'next' || cmd === 'stepIn' || cmd === 'stepOut') {{
    counterVal += 1;
    currentLine += 1;
    sendResp(req, {{}});
    send({{
      type: 'event',
      event: 'stopped',
      body: {{ reason: 'step', threadId: 1 }}
    }});
    return;
  }}
  if (cmd === 'continue') {{
    sendResp(req, {{ allThreadsContinued: true }});
    send({{ type: 'event', event: 'terminated' }});
    return;
  }}
  if (cmd === 'disconnect') {{
    sendResp(req, {{}});
    setTimeout(() => process.exit(0), 20);
    return;
  }}
  sendResp(req, {{}});
}}

process.stdin.on('data', (chunk) => {{
  buf = Buffer.concat([buf, chunk]);
  while (true) {{
    const headerEnd = buf.indexOf('\r\n\r\n');
    if (headerEnd === -1) break;
    const header = buf.slice(0, headerEnd).toString('ascii');
    const m = /content-length:\s*(\d+)/i.exec(header);
    if (!m) {{
      buf = buf.slice(headerEnd + 4);
      continue;
    }}
    const len = parseInt(m[1], 10);
    const bodyStart = headerEnd + 4;
    if (buf.length < bodyStart + len) break;
    const body = buf.slice(bodyStart, bodyStart + len).toString('utf8');
    buf = buf.slice(bodyStart + len);
    try {{
      handleRequest(JSON.parse(body));
    }} catch (_) {{}}
  }}
}});
"#
    );

    std::fs::write(&script_path, script).expect("failed to write mock DAP adapter");
    script_path
}

/// Build an in-memory `.vsix` archive (`extension/package.json` + additional assets).
pub fn build_vsix_bytes(package_json: &Value, extra_files: &[(&str, &str)]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

        let pkg_bytes = serde_json::to_vec_pretty(package_json).expect("serialize package.json");
        zip.start_file("extension/package.json", options)
            .expect("start extension/package.json");
        zip.write_all(&pkg_bytes)
            .expect("write extension/package.json");

        for (rel_path, content) in extra_files {
            let trimmed = rel_path.trim_start_matches(['/', '\\']).replace('\\', "/");
            let entry_name = format!("extension/{}", trimmed);
            zip.start_file(&entry_name, options)
                .expect("start extra VSIX entry");
            zip.write_all(content.as_bytes())
                .expect("write extra VSIX entry");
        }
        zip.finish().expect("finish zip");
    }
    cursor.into_inner()
}

/// Fixture definition for one of the 14 synthetic top-extension compatibility suites.
pub struct Top14Fixture {
    pub id: &'static str,
    pub namespace: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub has_main_js: bool,
    pub test_command: Option<&'static str>,
    pub package_json: Value,
    pub vsix_bytes: Vec<u8>,
}

fn common_extension_script(ext_label: &str, cmd_id: Option<&str>) -> String {
    let cmd_block = if let Some(cmd) = cmd_id {
        format!(
            r#"
  context.subscriptions.push(
    vscode.commands.registerCommand('{cmd}', async () => {{
      const prev = await context.secrets.get('probeSecret');
      await context.secrets.store('probeSecret', '{ext_label}:ok');
      const now = await context.secrets.get('probeSecret');
      return {{ ext: '{ext_label}', cmd: '{cmd}', prev: prev === undefined ? null : prev, stored: now }};
    }})
  );"#
        )
    } else {
        String::new()
    };

    format!(
        r#"const vscode = require('vscode');
exports.activate = async function(context) {{
  const log = vscode.window.createOutputChannel('{ext_label}', {{ log: true }});
  log.info('{ext_label} activated');
  context.subscriptions.push(log);{cmd_block}
  return {{ activated: '{ext_label}' }};
}};
"#
    )
}

type Top14SpecRow = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    bool,
    Option<&'static str>,
    Value,
    Vec<(&'static str, String)>,
);

/// Build synthetic `.vsix` fixtures representing all 14 target top VS Code extensions.
pub fn build_top14_vsix_fixtures() -> Vec<Top14Fixture> {
    let specs: [Top14SpecRow; 14] = [
        (
            "esbenp.prettier-vscode",
            "esbenp",
            "prettier-vscode",
            "11.0.0",
            true,
            Some("prettier.forceFormatDocument"),
            json!({
                "name": "prettier-vscode",
                "publisher": "esbenp",
                "version": "11.0.0",
                "displayName": "Prettier - Code formatter",
                "description": "Code formatter using prettier",
                "categories": ["Formatters"],
                "keywords": ["prettier", "formatter"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "commands": [{ "command": "prettier.forceFormatDocument", "title": "Format Document With...", "category": "Prettier" }],
                    "configuration": { "title": "Prettier", "properties": { "prettier.semi": { "type": "boolean", "default": true } } }
                }
            }),
            vec![("extension.js", common_extension_script("prettier-vscode", Some("prettier.forceFormatDocument")))],
        ),
        (
            "dbaeumer.vscode-eslint",
            "dbaeumer",
            "vscode-eslint",
            "3.0.10",
            true,
            Some("eslint.restart"),
            json!({
                "name": "vscode-eslint",
                "publisher": "dbaeumer",
                "version": "3.0.10",
                "displayName": "ESLint",
                "categories": ["Linters"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "commands": [{ "command": "eslint.restart", "title": "Restart ESLint Server", "category": "ESLint" }],
                    "problemMatchers": [{
                        "name": "eslint-custom",
                        "owner": "eslint",
                        "severity": "warning",
                        "pattern": { "regexp": "^(.*):(\\d+):(\\d+):\\s+(.*)$", "file": 1, "line": 2, "column": 3, "message": 4 }
                    }]
                }
            }),
            vec![("extension.js", common_extension_script("vscode-eslint", Some("eslint.restart")))],
        ),
        (
            "eamodio.gitlens",
            "eamodio",
            "gitlens",
            "15.6.2",
            true,
            Some("gitlens.showQuickRepoStatus"),
            json!({
                "name": "gitlens",
                "publisher": "eamodio",
                "version": "15.6.2",
                "displayName": "GitLens — Git supercharged",
                "categories": ["SCM Providers", "Other"],
                "engines": { "vscode": "^1.82.0" },
                "license": "MIT",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "viewsContainers": { "activitybar": [{ "id": "gitlens", "title": "GitLens", "icon": "resources/gitlens.svg" }] },
                    "views": { "gitlens": [{ "id": "gitlens.views.home", "name": "Home", "type": "webview" }] },
                    "viewsWelcome": [{ "view": "gitlens.views.home", "contents": "Open a Git repository to inspect blame history." }],
                    "submenus": [{ "id": "gitlens.submenu.commit", "label": "GitLens Actions" }],
                    "menus": { "editor/context": [{ "submenu": "gitlens.submenu.commit", "group": "gitlens" }] },
                    "commands": [{ "command": "gitlens.showQuickRepoStatus", "title": "GitLens: Show Repository Status" }]
                }
            }),
            vec![(
                "extension.js",
                r#"const vscode = require('vscode');
exports.activate = async function(context) {
  const providerDisp = vscode.workspace.registerTextDocumentContentProvider('gitlens-rev', {
    provideTextDocumentContent: (uri) => 'commit rev for ' + uri.path,
  });
  const wvDisp = vscode.window.registerWebviewViewProvider('gitlens.views.home', {
    resolveWebviewView(wv) {
      wv.title = 'GitLens Home';
      wv.webview.html = '<h1>GitLens Ready</h1>';
    }
  });
  const cmdDisp = vscode.commands.registerCommand('gitlens.showQuickRepoStatus', () => ({ repo: 'clean' }));
  context.subscriptions.push(providerDisp, wvDisp, cmdDisp);
  return { activated: 'gitlens' };
};
"#
                .to_string(),
            )],
        ),
        (
            "rust-lang.rust-analyzer",
            "rust-lang",
            "rust-analyzer",
            "0.3.2100",
            true,
            Some("rust-analyzer.analyzerStatus"),
            json!({
                "name": "rust-analyzer",
                "publisher": "rust-lang",
                "version": "0.3.2100",
                "displayName": "rust-analyzer",
                "categories": ["Programming Languages"],
                "engines": { "vscode": "^1.82.0" },
                "license": "MIT OR Apache-2.0",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "languages": [{ "id": "rust", "extensions": [".rs"] }],
                    "commands": [{ "command": "rust-analyzer.analyzerStatus", "title": "rust-analyzer: Status" }],
                    "problemMatchers": [{ "name": "ra-cargo", "base": "$rustc", "owner": "rust-analyzer" }]
                }
            }),
            vec![("extension.js", common_extension_script("rust-analyzer", Some("rust-analyzer.analyzerStatus")))],
        ),
        (
            "ms-python.python",
            "ms-python",
            "python",
            "2024.16.1",
            true,
            Some("python.interpreterInfo"),
            json!({
                "name": "python",
                "publisher": "ms-python",
                "version": "2024.16.1",
                "displayName": "Python",
                "categories": ["Programming Languages", "Linters"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "languages": [{ "id": "python", "extensions": [".py"] }],
                    "commands": [{ "command": "python.interpreterInfo", "title": "Python: Interpreter Info" }]
                }
            }),
            vec![("extension.js", common_extension_script("python", Some("python.interpreterInfo")))],
        ),
        (
            "golang.go",
            "golang",
            "go",
            "0.44.0",
            true,
            Some("go.version"),
            json!({
                "name": "go",
                "publisher": "golang",
                "version": "0.44.0",
                "displayName": "Go",
                "categories": ["Programming Languages", "Debuggers"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "languages": [{ "id": "go", "extensions": [".go"] }],
                    "commands": [{ "command": "go.version", "title": "Go: Show Version" }]
                }
            }),
            vec![("extension.js", common_extension_script("go", Some("go.version")))],
        ),
        (
            "ms-vscode.cpptools",
            "ms-vscode",
            "cpptools",
            "1.22.11",
            true,
            Some("C_Cpp.ConfigurationEdit"),
            json!({
                "name": "cpptools",
                "publisher": "ms-vscode",
                "version": "1.22.11",
                "displayName": "C/C++",
                "categories": ["Programming Languages", "Debuggers"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "languages": [{ "id": "cpp", "extensions": [".cpp", ".hpp"] }],
                    "commands": [{ "command": "C_Cpp.ConfigurationEdit", "title": "C/C++: Edit Configurations" }],
                    "problemMatchers": [{ "name": "cpptools-gcc", "base": "$gcc", "owner": "cpp" }]
                }
            }),
            vec![("extension.js", common_extension_script("cpptools", Some("C_Cpp.ConfigurationEdit")))],
        ),
        (
            "ms-azuretools.vscode-docker",
            "ms-azuretools",
            "vscode-docker",
            "1.29.3",
            true,
            Some("vscode-docker.registries.refresh"),
            json!({
                "name": "vscode-docker",
                "publisher": "ms-azuretools",
                "version": "1.29.3",
                "displayName": "Docker",
                "categories": ["Other"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "viewsContainers": { "activitybar": [{ "id": "docker", "title": "Docker", "icon": "resources/docker.svg" }] },
                    "views": { "docker": [{ "id": "vscode-docker.views.containers", "name": "Containers", "type": "tree" }] },
                    "jsonValidation": [{ "fileMatch": "docker-compose*.json", "url": "./schemas/compose-schema.json" }],
                    "commands": [{ "command": "vscode-docker.registries.refresh", "title": "Docker: Refresh Registries" }]
                }
            }),
            vec![
                ("extension.js", common_extension_script("vscode-docker", Some("vscode-docker.registries.refresh"))),
                ("schemas/compose-schema.json", r#"{ "type": "object" }"#.to_string()),
            ],
        ),
        (
            "PKief.material-icon-theme",
            "PKief",
            "material-icon-theme",
            "5.14.1",
            false,
            None,
            json!({
                "name": "material-icon-theme",
                "publisher": "PKief",
                "version": "5.14.1",
                "displayName": "Material Icon Theme",
                "categories": ["Themes"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "activationEvents": ["*"],
                "contributes": {
                    "iconThemes": [{
                        "id": "material-icon-theme",
                        "label": "Material Icon Theme",
                        "path": "./icons/material-icons.json"
                    }],
                    "productIconThemes": [{
                        "id": "material-product-icons",
                        "label": "Material Product Icons",
                        "path": "./icons/material-product-icons.json"
                    }]
                }
            }),
            vec![
                (
                    "icons/material-icons.json",
                    json!({
                        "iconDefinitions": {
                            "_rust": { "iconPath": "./rust.svg", "fontColor": "#dea584" },
                            "_folder_src": { "iconPath": "./folder-src.svg" }
                        },
                        "fileExtensions": { "rs": "_rust" },
                        "folderNames": { "src": "_folder_src" }
                    })
                    .to_string(),
                ),
                (
                    "icons/material-product-icons.json",
                    json!({
                        "fonts": [{ "id": "material-codicon", "src": [{ "path": "./codicon.woff", "format": "woff" }] }],
                        "iconDefinitions": { "explorer-view-icon": { "fontCharacter": "\\eb00" } }
                    })
                    .to_string(),
                ),
            ],
        ),
        (
            "dracula-theme.theme-dracula",
            "dracula-theme",
            "theme-dracula",
            "2.25.1",
            false,
            None,
            json!({
                "name": "theme-dracula",
                "publisher": "dracula-theme",
                "version": "2.25.1",
                "displayName": "Dracula Official",
                "categories": ["Themes"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "activationEvents": ["*"],
                "contributes": {
                    "themes": [{
                        "label": "Dracula",
                        "uiTheme": "vs-dark",
                        "path": "./themes/dracula.json"
                    }]
                }
            }),
            vec![(
                "themes/dracula.json",
                json!({
                    "name": "Dracula",
                    "type": "dark",
                    "colors": { "editor.background": "#282a36", "editor.foreground": "#f8f8f2" },
                    "tokenColors": []
                })
                .to_string(),
            )],
        ),
        (
            "enkia.tokyo-night",
            "enkia",
            "tokyo-night",
            "1.0.9",
            false,
            None,
            json!({
                "name": "tokyo-night",
                "publisher": "enkia",
                "version": "1.0.9",
                "displayName": "Tokyo Night",
                "categories": ["Themes"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "activationEvents": ["*"],
                "contributes": {
                    "themes": [{
                        "label": "Tokyo Night",
                        "uiTheme": "vs-dark",
                        "path": "./themes/tokyo-night.json"
                    }]
                }
            }),
            vec![(
                "themes/tokyo-night.json",
                json!({
                    "name": "Tokyo Night",
                    "type": "dark",
                    "colors": { "editor.background": "#1a1b26", "editor.foreground": "#a9b1d6" },
                    "tokenColors": []
                })
                .to_string(),
            )],
        ),
        (
            "yzhang.markdown-all-in-one",
            "yzhang",
            "markdown-all-in-one",
            "3.6.2",
            true,
            Some("markdown.extension.toc.create"),
            json!({
                "name": "markdown-all-in-one",
                "publisher": "yzhang",
                "version": "3.6.2",
                "displayName": "Markdown All in One",
                "categories": ["Other"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "commands": [{ "command": "markdown.extension.toc.create", "title": "Create Table of Contents" }],
                    "keybindings": [{ "command": "markdown.extension.toc.create", "key": "ctrl+alt+t", "when": "editorTextFocus" }]
                }
            }),
            vec![("extension.js", common_extension_script("markdown-all-in-one", Some("markdown.extension.toc.create")))],
        ),
        (
            "usernamehw.errorlens",
            "usernamehw",
            "errorlens",
            "3.20.0",
            true,
            Some("errorLens.toggle"),
            json!({
                "name": "errorlens",
                "publisher": "usernamehw",
                "version": "3.20.0",
                "displayName": "Error Lens",
                "categories": ["Linters", "Other"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "commands": [{ "command": "errorLens.toggle", "title": "Error Lens: Toggle" }],
                    "configuration": { "title": "Error Lens", "properties": { "errorLens.enabled": { "type": "boolean", "default": true } } }
                }
            }),
            vec![("extension.js", common_extension_script("errorlens", Some("errorLens.toggle")))],
        ),
        (
            "rangav.vscode-thunder-client",
            "rangav",
            "vscode-thunder-client",
            "2.27.3",
            true,
            Some("thunder-client.new-request"),
            json!({
                "name": "vscode-thunder-client",
                "publisher": "rangav",
                "version": "2.27.3",
                "displayName": "Thunder Client",
                "categories": ["Testing", "Other"],
                "engines": { "vscode": "^1.80.0" },
                "license": "MIT",
                "main": "./extension.js",
                "activationEvents": ["*"],
                "contributes": {
                    "viewsContainers": { "activitybar": [{ "id": "thunder-client", "title": "Thunder Client", "icon": "images/tc.svg" }] },
                    "views": { "thunder-client": [{ "id": "thunder-client.sidebar", "name": "Collections", "type": "tree" }] },
                    "commands": [{ "command": "thunder-client.new-request", "title": "New Request" }]
                }
            }),
            vec![(
                "extension.js",
                r#"const vscode = require('vscode');
exports.activate = async function(context) {
  const mem = new Map();
  const fsDisp = vscode.workspace.registerFileSystemProvider('tcfs', {
    onDidChangeFile: new vscode.EventEmitter().event,
    stat: () => ({ type: vscode.FileType.File, ctime: 0, mtime: 1, size: 4 }),
    readDirectory: () => [],
    createDirectory() {},
    readFile: (u) => mem.get(u.path) || Buffer.from('{}'),
    writeFile: (u, b) => { mem.set(u.path, Buffer.from(b)); },
    delete: (u) => { mem.delete(u.path); },
    rename() {},
  });
  const cmdDisp = vscode.commands.registerCommand('thunder-client.new-request', async () => {
    await vscode.workspace.fs.writeFile(vscode.Uri.parse('tcfs:///req.json'), Buffer.from('{"ok":1}'));
    const raw = await vscode.workspace.fs.readFile(vscode.Uri.parse('tcfs:///req.json'));
    await context.secrets.store('apiKey', 'tc_secret_123');
    const sec = await context.secrets.get('apiKey');
    return { payload: Buffer.from(raw).toString('utf8'), secret: sec };
  });
  context.subscriptions.push(fsDisp, cmdDisp);
  return { activated: 'vscode-thunder-client' };
};
"#
                .to_string(),
            )],
        ),
    ];

    specs
        .into_iter()
        .map(
            |(id, namespace, name, version, has_main_js, test_command, package_json, extra)| {
                let extra_refs: Vec<(&str, &str)> =
                    extra.iter().map(|(p, c)| (*p, c.as_str())).collect();
                let vsix_bytes = build_vsix_bytes(&package_json, &extra_refs);
                Top14Fixture {
                    id,
                    namespace,
                    name,
                    version,
                    has_main_js,
                    test_command,
                    package_json,
                    vsix_bytes,
                }
            },
        )
        .collect()
}
