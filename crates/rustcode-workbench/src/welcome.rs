//! The Welcome (Get Started) page: start actions (including Clone Repository &
//! Open Workspace), recently opened folders/workspaces, `"Show welcome page on
//! startup"` setting binding (`workbench.startupEditor`), and interactive
//! rich-Markdown Walkthroughs with persisted step completion state.

use parking_lot::RwLock;
use rustcode_ext_host::manifest::WalkthroughContribution;
use rustcode_platform::configuration::jsonc_edit::set_jsonc_property;
use rustcode_platform::configuration::{ConfigurationService, ConfigurationTarget};
use rustcode_platform::render::{
    measure_markdown, push_label_glyph_runs, render_markdown, CursorShape, EventResult,
    FontMetrics, InputEvent, MarkdownRenderOptions, MouseButton, Point, Quad, Rect, Rgba, Scene,
    View, WorkbenchThemeStyles,
};
use rustcode_platform::storage::{MementoScope, StorageBackend, StorageError};
use rustcode_platform::theme::ColorTheme;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const WELCOME_URI: &str = "rustcode://welcome";

/// Extension ID used when persisting walkthrough completion state in `StorageBackend`.
pub const WALKTHROUGH_STORAGE_EXT: &str = "rustcode.welcome";
/// Memento key used when persisting walkthrough completion state in `StorageBackend`.
pub const WALKTHROUGH_COMPLETED_KEY: &str = "walkthroughCompletedSteps";
/// Setting key bound to the `"Show welcome page on startup"` checkbox.
pub const STARTUP_EDITOR_SETTING: &str = "workbench.startupEditor";

const MAX_RECENT: usize = 8;

/// Link label and command of the Start and Help sections.
const START_LINKS: [(&str, &str); 5] = [
    ("$(new-file) New File...", "workbench.action.files.newUntitledFile"),
    ("$(go-to-file) Open File...", "workbench.action.files.openFile"),
    ("$(folder-opened) Open Folder...", "workbench.action.files.openFolder"),
    ("$(root-folder-opened) Open Workspace...", "workbench.action.openWorkspace"),
    ("$(repo-clone) Clone Git Repository...", "git.clone"),
];
const HELP_LINKS: [(&str, &str); 3] = [
    ("$(terminal) Show All Commands", "workbench.action.showCommands"),
    ("$(keyboard) Keyboard Shortcuts", "workbench.action.openGlobalKeybindings"),
    ("$(symbol-color) Color Theme", "workbench.action.selectTheme"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WelcomeAction {
    Command(String),
    OpenRecent(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkthroughStep {
    pub id: String,
    pub title: String,
    pub description_md: String,
    pub completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Walkthrough {
    pub id: String,
    pub title: String,
    pub description: String,
    pub steps: Vec<WalkthroughStep>,
}

impl Walkthrough {
    pub fn default_get_started() -> Self {
        Self {
            id: "rustcode.getStarted".to_string(),
            title: "Get Started with RustCode".to_string(),
            description: "Customize themes, explore commands, and preview rich Markdown."
                .to_string(),
            steps: vec![
                WalkthroughStep {
                    id: "pickTheme".to_string(),
                    title: "Choose your Color & Icon Themes".to_string(),
                    description_md: concat!(
                        "Personalize your workspace with **Color Themes**, **SVG File Icons**, ",
                        "and **Product Icon Themes**.\n\n",
                        "- [Choose Color Theme](command:workbench.action.selectTheme)\n",
                        "- [Choose File Icon Theme](command:workbench.action.selectIconTheme)\n",
                        "- [Choose Product Icon Theme](command:workbench.action.selectProductIconTheme)"
                    )
                    .to_string(),
                    completed: false,
                },
                WalkthroughStep {
                    id: "commands".to_string(),
                    title: "Find & Run Commands".to_string(),
                    description_md: concat!(
                        "Use the Command Palette (`Ctrl+Shift+P`) to invoke any workbench ",
                        "or extension command.\n\n",
                        "- [Show All Commands](command:workbench.action.showCommands)\n",
                        "- [Keyboard Shortcuts](command:workbench.action.openGlobalKeybindings)"
                    )
                    .to_string(),
                    completed: false,
                },
                WalkthroughStep {
                    id: "markdownAndNotebooks".to_string(),
                    title: "Preview Markdown & Notebooks".to_string(),
                    description_md: concat!(
                        "Open `.ipynb` notebooks or preview Markdown files side-by-side.\n\n",
                        "```rust\nfn main() { println!(\"Welcome to RustCode\"); }\n```\n\n",
                        "- [Open Folder](command:workbench.action.files.openFolder)"
                    )
                    .to_string(),
                    completed: false,
                },
            ],
        }
    }

    /// Additional built-in RustCode walkthroughs covering core workflows, Git, and debugging.
    pub fn additional_builtins() -> Vec<Self> {
        vec![
            Self {
                id: "rustcode.fundamentals".to_string(),
                title: "Learn the Fundamentals".to_string(),
                description: "Navigate fast with Quick Open, Search Editor, and Settings."
                    .to_string(),
                steps: vec![
                    WalkthroughStep {
                        id: "quickOpen".to_string(),
                        title: "Jump Anywhere with Quick Open".to_string(),
                        description_md: concat!(
                            "Press `Ctrl+P` to jump to files, or switch modes dynamically with ",
                            "`>` (commands), `@` (symbols), `#` (workspace symbols), and `:` (lines).\n\n",
                            "- [Open Quick Open](command:workbench.action.quickOpen)"
                        )
                        .to_string(),
                        completed: false,
                    },
                    WalkthroughStep {
                        id: "settingsAndKeys".to_string(),
                        title: "Customize Settings & Keybindings".to_string(),
                        description_md: concat!(
                            "Edit **User**, **Workspace**, and **Language** settings or record ",
                            "multi-key chords with physical scan codes.\n\n",
                            "- [Open Settings](command:workbench.action.openSettings)\n",
                            "- [Open Keyboard Shortcuts](command:workbench.action.openGlobalKeybindings)"
                        )
                        .to_string(),
                        completed: false,
                    },
                ],
            },
            Self {
                id: "rustcode.gitAndDebug".to_string(),
                title: "Git & Debugging".to_string(),
                description: "Clone repositories, review diffs, and launch debug sessions."
                    .to_string(),
                steps: vec![
                    WalkthroughStep {
                        id: "cloneRepo".to_string(),
                        title: "Clone a Git Repository".to_string(),
                        description_md: concat!(
                            "Start working on an existing repository or open a `.code-workspace` ",
                            "multi-root workspace.\n\n",
                            "- [Clone Repository](command:git.clone)\n",
                            "- [Open Workspace](command:workbench.action.openWorkspace)"
                        )
                        .to_string(),
                        completed: false,
                    },
                    WalkthroughStep {
                        id: "startDebug".to_string(),
                        title: "Run & Debug Your Project".to_string(),
                        description_md: concat!(
                            "Set breakpoints in the gutter and launch your debugger with `F5`.\n\n",
                            "- [Start Debugging](command:workbench.action.debug.start)"
                        )
                        .to_string(),
                        completed: false,
                    },
                ],
            },
        ]
    }

    /// Converts an extension's `contributes.walkthroughs` manifest contribution into a
    /// renderable [`Walkthrough`], resolving Markdown and image/SVG media paths relative to
    /// `extension_root` when present.
    pub fn from_contribution(
        extension_id: &str,
        contrib: &WalkthroughContribution,
        extension_root: Option<&Path>,
    ) -> Self {
        let steps = contrib
            .steps
            .iter()
            .map(|step| {
                let mut desc = step.description.clone().unwrap_or_default();
                if let Some(media) = &step.media {
                    if let Some(md_rel) = media.get("markdown").and_then(Value::as_str) {
                        if let Some(root) = extension_root {
                            if let Some(md_path) = resolve_contained_asset_path(root, md_rel) {
                                if let Ok(md_text) = std::fs::read_to_string(&md_path) {
                                    if !desc.is_empty() {
                                        desc.push_str("\n\n");
                                    }
                                    desc.push_str(&md_text);
                                }
                            }
                        }
                    }
                    let img_rel = media
                        .get("image")
                        .or_else(|| media.get("svg"))
                        .and_then(|v| {
                            v.as_str()
                                .or_else(|| v.get("dark").and_then(Value::as_str))
                                .or_else(|| v.get("light").and_then(Value::as_str))
                        });
                    if let Some(rel) = img_rel.filter(|r| is_safe_relative_asset_path(r)) {
                        let alt = media
                            .get("altText")
                            .and_then(Value::as_str)
                            .unwrap_or(&step.title);
                        if !desc.is_empty() {
                            desc.push_str("\n\n");
                        }
                        desc.push_str(&format!("![{alt}]({rel})"));
                    }
                }
                WalkthroughStep {
                    id: step.id.clone(),
                    title: step.title.clone(),
                    description_md: desc,
                    completed: false,
                }
            })
            .collect();

        let qualified_id = if extension_id.trim().is_empty() {
            contrib.id.clone()
        } else {
            format!("{}.{}", extension_id.trim(), contrib.id)
        };
        Self {
            id: qualified_id,
            title: contrib.title.clone(),
            description: contrib.description.clone().unwrap_or_default(),
            steps,
        }
    }
}

/// Returns `true` if `rel` is a non-empty relative path without parent traversal or root/prefix components.
fn is_safe_relative_asset_path(rel: &str) -> bool {
    let trimmed = rel.trim();
    if trimmed.is_empty() {
        return false;
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return false;
    }
    !p.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    })
}

/// Resolves `rel` strictly inside `root`, rejecting path traversal, absolute paths, and symlink escapes.
fn resolve_contained_asset_path(root: &Path, rel: &str) -> Option<PathBuf> {
    if !is_safe_relative_asset_path(rel) {
        return None;
    }
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let canonical_candidate = std::fs::canonicalize(root.join(rel.trim())).ok()?;
    canonical_candidate
        .starts_with(&canonical_root)
        .then_some(canonical_candidate)
}

/// Returns `true` if `path` points to a VS Code `.code-workspace` file.
pub fn is_workspace_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("code-workspace"))
}

/// Evaluates whether a `workbench.startupEditor` value enables showing Welcome on startup.
pub fn startup_editor_shows_welcome(value: Option<&Value>) -> bool {
    match value.and_then(Value::as_str).map(str::trim) {
        None | Some("") => true,
        Some(v) => {
            v.eq_ignore_ascii_case("welcomePage")
                || v.eq_ignore_ascii_case("welcomePageInEmptyWorkbench")
        }
    }
}

pub struct WelcomeView {
    recent: Vec<PathBuf>,
    pub walkthrough: Walkthrough,
    builtin_walkthroughs: Vec<Walkthrough>,
    pub contributed_walkthroughs: Vec<Walkthrough>,
    pub active_walkthrough_index: usize,
    pub active_step: usize,
    pub color_theme: Option<ColorTheme>,
    /// Bound to `workbench.startupEditor` (`true` => `"welcomePage"`, `false` => `"none"`).
    pub show_on_startup: bool,
    completed_steps: HashMap<String, HashSet<String>>,
    walkthrough_base_dirs: HashMap<String, PathBuf>,
    storage: Option<Arc<dyn StorageBackend>>,
    config: Option<ConfigurationService>,
    user_settings_path: Option<PathBuf>,
    hovered_point: Option<Point>,
    scroll_top: RwLock<f32>,
    max_scroll: RwLock<f32>,
    hit_targets: RwLock<Vec<(Rect, WelcomeAction)>>,
    step_targets: RwLock<Vec<(Rect, usize)>>,
    step_checkbox_targets: RwLock<Vec<(Rect, usize)>>,
    walkthrough_targets: RwLock<Vec<(Rect, usize)>>,
    startup_checkbox_target: RwLock<Option<Rect>>,
    last_action: Option<WelcomeAction>,
}

impl Default for WelcomeView {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl WelcomeView {
    pub fn new(mut recent: Vec<PathBuf>) -> Self {
        recent.truncate(MAX_RECENT);
        Self {
            recent,
            walkthrough: Walkthrough::default_get_started(),
            builtin_walkthroughs: Walkthrough::additional_builtins(),
            contributed_walkthroughs: Vec::new(),
            active_walkthrough_index: 0,
            active_step: 0,
            color_theme: None,
            show_on_startup: true,
            completed_steps: HashMap::new(),
            walkthrough_base_dirs: HashMap::new(),
            storage: None,
            config: None,
            user_settings_path: None,
            hovered_point: None,
            scroll_top: RwLock::new(0.0),
            max_scroll: RwLock::new(0.0),
            hit_targets: RwLock::new(Vec::new()),
            step_targets: RwLock::new(Vec::new()),
            step_checkbox_targets: RwLock::new(Vec::new()),
            walkthrough_targets: RwLock::new(Vec::new()),
            startup_checkbox_target: RwLock::new(None),
            last_action: None,
        }
    }

    /// Returns the list of recently opened folders and `.code-workspace` workspaces.
    pub fn recent_workspaces(&self) -> &[PathBuf] {
        &self.recent
    }

    /// Replaces the displayed recent folders/workspaces list (capped to `MAX_RECENT`).
    pub fn set_recent_workspaces(&mut self, mut recent: Vec<PathBuf>) {
        recent.truncate(MAX_RECENT);
        self.recent = recent;
    }

    /// Inserts or promotes `path` to the front of the recent workspaces list.
    pub fn add_recent_workspace(&mut self, path: PathBuf) {
        self.recent.retain(|existing| existing != &path);
        self.recent.insert(0, path);
        self.recent.truncate(MAX_RECENT);
    }

    /// Associates a base asset directory for resolving relative Markdown media inside `walkthrough_id`.
    pub fn set_walkthrough_base_dir(&mut self, walkthrough_id: impl Into<String>, dir: PathBuf) {
        self.walkthrough_base_dirs
            .insert(walkthrough_id.into(), dir);
    }

    /// Binds a `StorageBackend` for automatic walkthrough completion persistence and loads any
    /// previously saved completion state immediately.
    pub fn bind_storage(&mut self, storage: Arc<dyn StorageBackend>) {
        let _ = self.load_completion_state(storage.as_ref());
        self.storage = Some(storage);
    }

    /// Binds a `ConfigurationService` (and optional `settings.json` path) so toggling the
    /// `"Show welcome page on startup"` checkbox updates `workbench.startupEditor`.
    pub fn bind_configuration(
        &mut self,
        config: ConfigurationService,
        user_settings_path: Option<PathBuf>,
    ) {
        self.sync_startup_editor_from_config(&config);
        self.config = Some(config);
        self.user_settings_path = user_settings_path;
    }

    /// Synchronizes `show_on_startup` from `workbench.startupEditor` in `config`.
    pub fn sync_startup_editor_from_config(&mut self, config: &ConfigurationService) -> bool {
        let val = config.get(STARTUP_EDITOR_SETTING);
        self.show_on_startup = startup_editor_shows_welcome(val.as_ref());
        self.show_on_startup
    }

    /// Sets `show_on_startup`, updates bound `ConfigurationService` (`workbench.startupEditor`),
    /// and writes to `user_settings_path` (comment-preserving JSONC) when configured.
    pub fn set_show_on_startup(&mut self, show: bool) {
        self.show_on_startup = show;
        let setting_val = Value::String(if show { "welcomePage" } else { "none" }.to_string());
        if let Some(config) = &self.config {
            let _ = config.update(
                STARTUP_EDITOR_SETTING,
                setting_val.clone(),
                ConfigurationTarget::User,
            );
        }
        if let Some(path) = &self.user_settings_path {
            let existing = std::fs::read_to_string(path).unwrap_or_else(|_| "{\n}\n".to_string());
            if let Ok(updated) =
                set_jsonc_property(&existing, STARTUP_EDITOR_SETTING, Some(&setting_val))
            {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(path, updated);
            }
        }
    }

    /// Toggles `show_on_startup` and returns the new value.
    pub fn toggle_show_on_startup(&mut self) -> bool {
        let next = !self.show_on_startup;
        self.set_show_on_startup(next);
        next
    }

    /// Returns the last rendered rect of the `"Show welcome page on startup"` checkbox.
    pub fn startup_checkbox_rect(&self) -> Option<Rect> {
        *self.startup_checkbox_target.read()
    }

    fn total_walkthrough_count(&self) -> usize {
        1 + self.builtin_walkthroughs.len() + self.contributed_walkthroughs.len()
    }

    fn apply_completed_state_to_walkthrough(&mut self, wt: &mut Walkthrough) {
        let entry = self.completed_steps.entry(wt.id.clone()).or_default();
        for step in &mut wt.steps {
            if step.completed {
                entry.insert(step.id.clone());
            } else if entry.contains(&step.id) {
                step.completed = true;
            }
        }
    }

    fn sync_all_walkthrough_completion_flags(&mut self) {
        let completed_map = self.completed_steps.clone();
        let sync_wt = |wt: &mut Walkthrough| {
            let set = completed_map.get(&wt.id);
            for step in &mut wt.steps {
                step.completed = set.is_some_and(|s| s.contains(&step.id));
            }
        };
        sync_wt(&mut self.walkthrough);
        for wt in &mut self.builtin_walkthroughs {
            sync_wt(wt);
        }
        for wt in &mut self.contributed_walkthroughs {
            sync_wt(wt);
        }
    }

    fn persist_completion_if_bound(&self) {
        if let Some(storage) = &self.storage {
            let _ = self.save_completion_state(storage.as_ref());
        }
    }

    pub fn set_contributed_walkthroughs(&mut self, mut walkthroughs: Vec<Walkthrough>) {
        for wt in &mut walkthroughs {
            self.apply_completed_state_to_walkthrough(wt);
        }
        self.contributed_walkthroughs = walkthroughs;
        let total = self.total_walkthrough_count();
        if self.active_walkthrough_index >= total {
            self.active_walkthrough_index = 0;
            self.active_step = 0;
        }
    }

    /// Registers a single extension `WalkthroughContribution` directly from a manifest.
    pub fn register_contributed_walkthrough(
        &mut self,
        extension_id: &str,
        contrib: &WalkthroughContribution,
        extension_root: Option<&Path>,
    ) {
        let mut wt = Walkthrough::from_contribution(extension_id, contrib, extension_root);
        if let Some(root) = extension_root {
            self.walkthrough_base_dirs
                .insert(wt.id.clone(), root.to_path_buf());
        }
        self.apply_completed_state_to_walkthrough(&mut wt);
        if let Some(existing) = self
            .contributed_walkthroughs
            .iter_mut()
            .find(|w| w.id == wt.id)
        {
            *existing = wt;
        } else {
            self.contributed_walkthroughs.push(wt);
        }
    }

    pub fn all_walkthroughs(&self) -> Vec<&Walkthrough> {
        let mut all = Vec::with_capacity(self.total_walkthrough_count());
        all.push(&self.walkthrough);
        for wt in &self.builtin_walkthroughs {
            all.push(wt);
        }
        for wt in &self.contributed_walkthroughs {
            all.push(wt);
        }
        all
    }

    pub fn active_walkthrough(&self) -> &Walkthrough {
        if self.active_walkthrough_index == 0 {
            &self.walkthrough
        } else {
            let idx = self.active_walkthrough_index - 1;
            if let Some(wt) = self.builtin_walkthroughs.get(idx) {
                wt
            } else {
                self.contributed_walkthroughs
                    .get(idx.saturating_sub(self.builtin_walkthroughs.len()))
                    .unwrap_or(&self.walkthrough)
            }
        }
    }

    fn active_walkthrough_mut(&mut self) -> &mut Walkthrough {
        if self.active_walkthrough_index == 0 {
            &mut self.walkthrough
        } else {
            let idx = self.active_walkthrough_index - 1;
            let builtin_len = self.builtin_walkthroughs.len();
            if idx < builtin_len {
                &mut self.builtin_walkthroughs[idx]
            } else {
                self.contributed_walkthroughs
                    .get_mut(idx - builtin_len)
                    .unwrap_or(&mut self.walkthrough)
            }
        }
    }

    pub fn select_walkthrough(&mut self, id: &str) -> bool {
        if self.walkthrough.id == id {
            self.active_walkthrough_index = 0;
            self.active_step = 0;
            return true;
        }
        if let Some(pos) = self.builtin_walkthroughs.iter().position(|w| w.id == id) {
            self.active_walkthrough_index = pos + 1;
            self.active_step = 0;
            return true;
        }
        if let Some(pos) = self
            .contributed_walkthroughs
            .iter()
            .position(|w| w.id == id)
        {
            self.active_walkthrough_index = 1 + self.builtin_walkthroughs.len() + pos;
            self.active_step = 0;
            return true;
        }
        false
    }

    /// Marks `(walkthrough_id, step_id)` completed/uncompleted and persists if storage is bound.
    pub fn set_step_completed(
        &mut self,
        walkthrough_id: &str,
        step_id: &str,
        completed: bool,
    ) -> bool {
        let mut found = false;
        for wt in std::iter::once(&mut self.walkthrough)
            .chain(self.builtin_walkthroughs.iter_mut())
            .chain(self.contributed_walkthroughs.iter_mut())
        {
            if wt.id == walkthrough_id {
                if let Some(step) = wt.steps.iter_mut().find(|s| s.id == step_id) {
                    step.completed = completed;
                    found = true;
                }
            }
        }
        if found {
            let entry = self
                .completed_steps
                .entry(walkthrough_id.to_string())
                .or_default();
            if completed {
                entry.insert(step_id.to_string());
            } else {
                entry.remove(step_id);
            }
            self.persist_completion_if_bound();
        }
        found
    }

    /// Toggles the completion checkbox of `(walkthrough_id, step_id)`.
    pub fn toggle_step_completed(&mut self, walkthrough_id: &str, step_id: &str) -> bool {
        let current = self.is_step_completed(walkthrough_id, step_id);
        self.set_step_completed(walkthrough_id, step_id, !current);
        !current
    }

    pub fn is_step_completed(&self, walkthrough_id: &str, step_id: &str) -> bool {
        self.all_walkthroughs()
            .into_iter()
            .find(|w| w.id == walkthrough_id)
            .and_then(|w| w.steps.iter().find(|s| s.id == step_id))
            .is_some_and(|s| s.completed)
    }

    /// Returns `(completed_count, total_count)` for `walkthrough_id`.
    pub fn completed_step_count(&self, walkthrough_id: &str) -> (usize, usize) {
        self.all_walkthroughs()
            .into_iter()
            .find(|w| w.id == walkthrough_id)
            .map(|w| {
                let done = w.steps.iter().filter(|s| s.completed).count();
                (done, w.steps.len())
            })
            .unwrap_or((0, 0))
    }

    /// Exports completed walkthrough step IDs as a deterministic JSON object
    /// `{ "<walkthrough_id>": ["<step_id>", ...] }`.
    pub fn export_completed_steps_json(&self) -> Value {
        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (wt_id, steps) in &self.completed_steps {
            if !steps.is_empty() {
                let mut list: Vec<String> = steps.iter().cloned().collect();
                list.sort();
                map.insert(wt_id.clone(), list);
            }
        }
        for wt in self.all_walkthroughs() {
            for step in &wt.steps {
                if step.completed {
                    let entry = map.entry(wt.id.clone()).or_default();
                    if !entry.contains(&step.id) {
                        entry.push(step.id.clone());
                        entry.sort();
                    }
                }
            }
        }
        json!(map)
    }

    /// Restores completed walkthrough step IDs from JSON produced by [`Self::export_completed_steps_json`].
    pub fn import_completed_steps_json(&mut self, value: &Value) {
        self.completed_steps.clear();
        if let Some(obj) = value.as_object() {
            for (wt_id, arr) in obj {
                if let Some(items) = arr.as_array() {
                    let set: HashSet<String> = items
                        .iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect();
                    if !set.is_empty() {
                        self.completed_steps.insert(wt_id.clone(), set);
                    }
                }
            }
        }
        self.sync_all_walkthrough_completion_flags();
    }

    /// Persists walkthrough step completion state to `StorageBackend` global memento.
    pub fn save_completion_state(&self, storage: &dyn StorageBackend) -> Result<(), StorageError> {
        let val = self.export_completed_steps_json();
        storage.memento_update(
            MementoScope::Global,
            WALKTHROUGH_STORAGE_EXT,
            WALKTHROUGH_COMPLETED_KEY,
            Some(val),
        )
    }

    /// Loads persisted walkthrough step completion state from `StorageBackend` global memento.
    pub fn load_completion_state(
        &mut self,
        storage: &dyn StorageBackend,
    ) -> Result<(), StorageError> {
        if let Some(val) = storage.memento_get(
            MementoScope::Global,
            WALKTHROUGH_STORAGE_EXT,
            WALKTHROUGH_COMPLETED_KEY,
        )? {
            self.import_completed_steps_json(&val);
        }
        Ok(())
    }

    pub fn set_theme(&mut self, theme: ColorTheme) {
        self.color_theme = Some(theme);
    }

    pub fn take_last_action(&mut self) -> Option<WelcomeAction> {
        self.last_action.take()
    }

    /// Rects of the links drawn by the last render.
    pub fn link_targets(&self) -> Vec<(Rect, WelcomeAction)> {
        self.hit_targets.read().clone()
    }

    pub fn cursor_shape_at(&self, pos: Point) -> CursorShape {
        if self.hit_targets.read().iter().any(|(r, _)| r.contains(pos))
            || self
                .step_targets
                .read()
                .iter()
                .any(|(r, _)| r.contains(pos))
            || self
                .step_checkbox_targets
                .read()
                .iter()
                .any(|(r, _)| r.contains(pos))
            || self
                .walkthrough_targets
                .read()
                .iter()
                .any(|(r, _)| r.contains(pos))
            || self
                .startup_checkbox_target
                .read()
                .is_some_and(|r| r.contains(pos))
        {
            CursorShape::Pointer
        } else {
            CursorShape::Default
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_walkthrough(
        &self,
        origin: Point,
        col_w: f32,
        content_clip: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
        targets: &mut Vec<(Rect, WelcomeAction)>,
        step_targets: &mut Vec<(Rect, usize)>,
        step_checkbox_targets: &mut Vec<(Rect, usize)>,
    ) -> f32 {
        let heading_size = font.font_size * 1.4;
        let mut y = origin.y;
        let x = origin.x;

        let heading = line(
            scene,
            "Walkthroughs",
            Point::new(x, y),
            col_w,
            font,
            heading_size,
            theme.editor_foreground,
        );
        y += heading.height() + 4.0;

        let active_wt = self.active_walkthrough();
        let all_wts = self.all_walkthroughs();
        let mut wt_targets = Vec::new();
        if all_wts.len() > 1 {
            let mut pill_x = x;
            let pill_h = (font.line_height + 4.0).max(20.0);
            for (wt_idx, wt) in all_wts.into_iter().enumerate() {
                let pill_w = (font.text_width(&wt.title) + 14.0).min(col_w);
                if pill_x > x && pill_x + pill_w > x + col_w {
                    pill_x = x;
                    y += pill_h + 4.0;
                }
                let pill_rect = Rect::from_xywh(pill_x, y, pill_w, pill_h);
                if let Some(visible_pill) = pill_rect.intersect(&content_clip) {
                    let is_sel = wt_idx == self.active_walkthrough_index;
                    scene.push_finite_quad(
                        Quad::new(pill_rect)
                            .with_background(if is_sel {
                                theme.interactive.welcome_tile_hover_bg
                            } else {
                                theme.interactive.welcome_tile_bg
                            })
                            .with_border(
                                if is_sel {
                                    theme.activity_bar_active_border
                                } else {
                                    theme.panel_border
                                },
                                1.0,
                            )
                            .with_corner_radius(3.0),
                    );
                    let label_rect =
                        Rect::from_xywh(pill_x + 7.0, y, (pill_w - 14.0).max(0.0), pill_h);
                    if label_rect.is_finite_positive() {
                        scene.push_clip(label_rect);
                        let _ = push_label_glyph_runs(
                            scene,
                            &wt.title,
                            Point::new(pill_x + 7.0, y + 2.0),
                            label_rect,
                            font,
                            font.font_size * 0.9,
                            theme.editor_foreground,
                            is_sel,
                            false,
                            false,
                        );
                        scene.pop_clip();
                    }
                    wt_targets.push((visible_pill, wt_idx));
                }
                pill_x += pill_w + 6.0;
            }
            y += pill_h + 8.0;
        }
        *self.walkthrough_targets.write() = wt_targets;

        let total_steps = active_wt.steps.len().max(1);
        let done_steps = active_wt.steps.iter().filter(|s| s.completed).count();
        let title_r = line(
            scene,
            &format!(
                "$(star-empty) {} ({}/{})",
                active_wt.title, done_steps, active_wt.steps.len()
            ),
            Point::new(x, y),
            col_w,
            font,
            font.font_size * 1.08,
            theme.editor_foreground,
        );
        y += title_r.height();

        let progress_ratio = (done_steps as f32 / total_steps as f32).clamp(0.0, 1.0);
        let bar_rect = Rect::from_xywh(x, y + 2.0, col_w, 4.0);
        scene.push_finite_quad(
            Quad::new(bar_rect)
                .with_background(theme.panel_border)
                .with_corner_radius(2.0),
        );
        if progress_ratio > 0.0 {
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(
                    x,
                    y + 2.0,
                    (col_w * progress_ratio).max(4.0),
                    4.0,
                ))
                .with_background(theme.interactive.welcome_progress_fg)
                .with_corner_radius(2.0),
            );
        }
        y += 14.0;

        let base_dir = self
            .walkthrough_base_dirs
            .get(&active_wt.id)
            .map(PathBuf::as_path);

        for (idx, step) in active_wt.steps.iter().enumerate() {
            let is_active = idx == self.active_step;
            let header_h = (font.line_height * 1.75).max(28.0);
            let md_opts = MarkdownRenderOptions {
                scroll_top: 0.0,
                padding: 8.0,
                scale_factor: 1.0,
                base_dir,
                color_theme: self.color_theme.as_ref(),
                monospace_font: None,
                hovered_point: self
                    .hovered_point
                    .filter(|p| content_clip.contains(*p)),
                default_foreground: Some(theme.editor_foreground),
                draw_scrollbar: false,
                clip_to_bounds: true,
            };
            let body_h = if is_active {
                measure_markdown(
                    &step.description_md,
                    (col_w - 16.0).max(80.0),
                    theme,
                    font,
                    &md_opts,
                )
                .max(font.line_height + 12.0)
            } else {
                0.0
            };
            let tile_h = header_h + if is_active { body_h + 6.0 } else { 0.0 };
            let tile_rect = Rect::from_xywh(x, y, col_w, tile_h);
            if tile_rect.max_y() <= content_clip.min_y() || tile_rect.min_y() >= content_clip.max_y()
            {
                y += tile_h + 8.0;
                continue;
            }
            let header_rect = Rect::from_xywh(x, y, col_w, header_h);
            let checkbox_hit_rect = Rect::from_xywh(x + 2.0, y, 26.0_f32.min(col_w), header_h);
            let is_hovered = self
                .hovered_point
                .is_some_and(|p| content_clip.contains(p) && header_rect.contains(p));
            let tile_bg = if is_hovered {
                theme.interactive.welcome_tile_hover_bg
            } else {
                theme.interactive.welcome_tile_bg
            };
            let border = if is_active {
                theme.activity_bar_active_border
            } else {
                theme.panel_border
            };
            scene.push_finite_quad(
                Quad::new(tile_rect)
                    .with_background(tile_bg)
                    .with_border(border, 1.0)
                    .with_corner_radius(4.0),
            );

            let check_icon = if step.completed {
                "$(pass-filled)"
            } else {
                "$(circle-large)"
            };
            let step_label = format!("{} {}", check_icon, step.title);
            let text_y = y + (header_h - font.line_height) * 0.5;
            let step_label_rect = Rect::from_xywh(x + 10.0, y, (col_w - 20.0).max(0.0), header_h);
            if step_label_rect.is_finite_positive() {
                scene.push_clip(step_label_rect);
                let _ = push_label_glyph_runs(
                    scene,
                    &step_label,
                    Point::new(x + 10.0, text_y),
                    step_label_rect,
                    font,
                    font.font_size,
                    theme.editor_foreground,
                    is_active,
                    false,
                    false,
                );
                scene.pop_clip();
            }
            if let Some(vis_cb) = checkbox_hit_rect.intersect(&content_clip) {
                step_checkbox_targets.push((vis_cb, idx));
            }
            if let Some(vis_hdr) = header_rect.intersect(&content_clip) {
                step_targets.push((vis_hdr, idx));
            }

            if is_active && body_h > 0.0 {
                let body_rect = Rect::from_xywh(
                    x + 8.0,
                    y + header_h,
                    (col_w - 16.0).max(80.0),
                    body_h,
                );
                let result = render_markdown(
                    &step.description_md,
                    body_rect,
                    theme,
                    font,
                    &md_opts,
                    scene,
                );
                for hit in result.link_hits {
                    if let Some(cmd) = hit.url.strip_prefix("command:") {
                        let cmd_id = cmd.split('?').next().unwrap_or(cmd).trim();
                        if !cmd_id.is_empty() {
                            if let Some(vis_hit) = hit.rect.intersect(&content_clip) {
                                targets.push((vis_hit, WelcomeAction::Command(cmd_id.to_string())));
                            }
                        }
                    }
                }
            }

            y += tile_h + 8.0;
        }
        y
    }
}

/// Draw one line of text and return the rect it occupies.
fn line(
    scene: &mut Scene,
    text: &str,
    origin: Point,
    width: f32,
    font: &FontMetrics,
    size: f32,
    color: Rgba,
) -> Rect {
    let height = (size * 1.8).round();
    let rect = Rect::from_xywh(origin.x, origin.y, width.max(0.0), height);
    if rect.is_finite_positive() {
        scene.push_clip(rect);
        let _ = push_label_glyph_runs(
            scene, text, origin, rect, font, size, color, false, false, false,
        );
        scene.pop_clip();
    }
    rect
}

impl View for WelcomeView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }
        let mut targets = Vec::new();
        let mut step_targets = Vec::new();
        let mut step_checkbox_targets = Vec::new();
        scene.push_clip(bounds);
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        let footer_h = 34.0;
        let footer_y = (bounds.max_y() - footer_h).max(bounds.min_y());
        let content_clip = Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y(),
            bounds.width(),
            (footer_y - bounds.min_y()).max(0.0),
        );
        let footer_rect = Rect::from_xywh(
            bounds.min_x(),
            footer_y,
            bounds.width(),
            (bounds.max_y() - footer_y).max(0.0),
        );

        let pad_x = if bounds.width() >= 240.0 {
            40.0
        } else {
            (bounds.width() * 0.12).max(8.0)
        };
        let x = bounds.min_x() + pad_x;
        let width = (bounds.width() - pad_x * 2.0).max(0.0);
        let prev_max = (*self.max_scroll.read()).max(0.0);
        let scroll = (*self.scroll_top.read()).clamp(0.0, prev_max);
        let mut recent_targets = Vec::new();

        if content_clip.is_finite_positive() && width > 0.0 {
            scene.push_clip(content_clip);

            let mut y = bounds.min_y() + 32.0 - scroll;
            let title_size = font.font_size * 2.2;
            let heading_size = font.font_size * 1.4;
            let link = theme.chrome.link_fg;

            let title = line(
                scene,
                "RustCode",
                Point::new(x, y),
                width,
                font,
                title_size,
                theme.editor_foreground,
            );
            y += title.height() + 16.0;

            let two_column = width >= 540.0;
            let left_w = if two_column {
                ((width - 36.0) * 0.44).clamp(200.0, 340.0)
            } else {
                width
            };
            let columns_top_y = y;

            for (heading, links) in [
                ("Start", START_LINKS.as_slice()),
                ("Help", HELP_LINKS.as_slice()),
            ] {
                let rect = line(
                    scene,
                    heading,
                    Point::new(x, y),
                    left_w,
                    font,
                    heading_size,
                    theme.editor_foreground,
                );
                y += rect.height() + 4.0;
                for &(label, command) in links {
                    let rect = line(
                        scene,
                        label,
                        Point::new(x, y),
                        left_w.min(320.0),
                        font,
                        font.font_size,
                        link,
                    );
                    if let Some(vis) = rect.intersect(&content_clip) {
                        targets.push((vis, WelcomeAction::Command(command.to_string())));
                    }
                    y += rect.height();
                }
                y += 16.0;
            }

            // Render Walkthroughs before pushing Recent hit targets so `link_targets().pop()`
            // keeps returning the last Recent entry for callers/tests expecting Recent last.
            let mut right_bottom_y = columns_top_y;
            if two_column {
                let right_x = x + left_w + 36.0;
                let right_w = (x + width - right_x).max(180.0);
                right_bottom_y = self.render_walkthrough(
                    Point::new(right_x, columns_top_y),
                    right_w,
                    content_clip,
                    theme,
                    font,
                    scene,
                    &mut targets,
                    &mut step_targets,
                    &mut step_checkbox_targets,
                );
            }

            let rect = line(
                scene,
                "Recent",
                Point::new(x, y),
                left_w,
                font,
                heading_size,
                theme.editor_foreground,
            );
            y += rect.height() + 4.0;
            if self.recent.is_empty() {
                let empty_r = line(
                    scene,
                    "You have no recent folders or workspaces.",
                    Point::new(x, y),
                    left_w,
                    font,
                    font.font_size,
                    theme.chrome.description_fg,
                );
                y += empty_r.height() + 12.0;
            }
            for path in &self.recent {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                let text = if is_workspace_file(path) {
                    format!("$(root-folder) {name} (Workspace)   {}", path.display())
                } else {
                    format!("$(folder) {name}   {}", path.display())
                };
                let rect = line(
                    scene,
                    &text,
                    Point::new(x, y),
                    left_w,
                    font,
                    font.font_size,
                    link,
                );
                if let Some(vis) = rect.intersect(&content_clip) {
                    recent_targets.push((vis, WelcomeAction::OpenRecent(path.clone())));
                }
                y += rect.height();
            }

            if !two_column {
                y += 16.0;
                y = self.render_walkthrough(
                    Point::new(x, y),
                    width,
                    content_clip,
                    theme,
                    font,
                    scene,
                    &mut targets,
                    &mut step_targets,
                    &mut step_checkbox_targets,
                );
            }

            let content_bottom_y = y.max(right_bottom_y);
            let total_h = (content_bottom_y + scroll - bounds.min_y() + 16.0).max(0.0);
            let new_max_scroll = (total_h - content_clip.height()).max(0.0);
            *self.max_scroll.write() = new_max_scroll;
            if scroll > new_max_scroll {
                *self.scroll_top.write() = new_max_scroll;
            }
            if new_max_scroll > 0.0 {
                theme.push_scrollbar(scene, content_clip, total_h, scroll.min(new_max_scroll));
            }
            scene.pop_clip();
        } else {
            self.walkthrough_targets.write().clear();
            *self.max_scroll.write() = 0.0;
            *self.scroll_top.write() = 0.0;
        }

        // Render footer with opaque backdrop so scrolled content can never bleed through.
        let mut startup_cb = None;
        if footer_rect.is_finite_positive() {
            scene.push_clip(footer_rect);
            scene.push_finite_quad(Quad::new(footer_rect).with_background(theme.editor_background));
            let sep_rect = Rect::from_xywh(
                bounds.min_x() + 24.0f32.min(bounds.width() * 0.25),
                footer_y,
                (bounds.width() - 48.0f32.min(bounds.width() * 0.5)).max(0.0),
                1.0,
            );
            scene.push_finite_quad(Quad::new(sep_rect).with_background(theme.panel_border));

            let cb_label = "Show welcome page on startup";
            let box_size = 15.0;
            let label_w = font.text_width(cb_label);
            let total_cb_w = (box_size + 8.0 + label_w + 8.0).min(width);
            let cb_x = x;
            let cb_y = footer_y + ((footer_h - box_size) * 0.5).max(4.0);
            let box_rect = Rect::from_xywh(cb_x, cb_y, box_size, box_size);
            let cb_hit_rect = Rect::from_xywh(
                cb_x,
                footer_y + 4.0,
                total_cb_w,
                (footer_h - 8.0).max(box_size),
            );
            startup_cb = cb_hit_rect.intersect(&footer_rect);

            scene.push_finite_quad(
                Quad::new(box_rect)
                    .with_background(if self.show_on_startup {
                        theme.activity_bar_active_border
                    } else {
                        theme.interactive.welcome_tile_bg
                    })
                    .with_border(
                        if self.show_on_startup {
                            theme.activity_bar_active_border
                        } else {
                            theme.panel_border
                        },
                        1.0,
                    )
                    .with_corner_radius(3.0),
            );
            if self.show_on_startup {
                let _ = push_label_glyph_runs(
                    scene,
                    "✓",
                    Point::new(cb_x + 2.5, cb_y - 1.0),
                    box_rect,
                    font,
                    font.font_size * 0.85,
                    theme.editor_background,
                    true,
                    false,
                    false,
                );
            }
            let label_y = footer_y + ((footer_h - font.line_height) * 0.5).max(2.0);
            let label_rect = Rect::from_xywh(
                cb_x + box_size + 8.0,
                footer_y,
                (width - box_size - 8.0).max(0.0),
                footer_h,
            );
            if label_rect.is_finite_positive() {
                let _ = push_label_glyph_runs(
                    scene,
                    cb_label,
                    Point::new(cb_x + box_size + 8.0, label_y),
                    label_rect,
                    font,
                    font.font_size,
                    theme.editor_foreground,
                    false,
                    false,
                    false,
                );
            }
            scene.pop_clip();
        }

        targets.extend(recent_targets);

        scene.pop_clip();
        *self.hit_targets.write() = targets;
        *self.step_targets.write() = step_targets;
        *self.step_checkbox_targets.write() = step_checkbox_targets;
        *self.startup_checkbox_target.write() = startup_cb;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseMove(mouse) => {
                self.hovered_point = bounds.contains(mouse.position).then_some(mouse.position);
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll) => {
                if !bounds.contains(scroll.position) || !scroll.delta_y.is_finite() {
                    return EventResult::Ignored;
                }
                let max_scroll = *self.max_scroll.read();
                if max_scroll <= 0.0 {
                    return EventResult::Ignored;
                }
                let mut scroll_top = self.scroll_top.write();
                let prev = *scroll_top;
                *scroll_top = (prev.min(max_scroll) - scroll.delta_y).clamp(0.0, max_scroll);
                if (*scroll_top - prev).abs() > f32::EPSILON {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::MouseDown(mouse) => {
                if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                if self
                    .startup_checkbox_target
                    .read()
                    .is_some_and(|r| r.contains(mouse.position))
                {
                    self.toggle_show_on_startup();
                    return EventResult::Consumed;
                }
                if let Some(wt_idx) = self
                    .walkthrough_targets
                    .read()
                    .iter()
                    .find(|(rect, _)| rect.contains(mouse.position))
                    .map(|(_, idx)| *idx)
                {
                    self.active_walkthrough_index = wt_idx;
                    self.active_step = 0;
                    return EventResult::Consumed;
                }
                let clicked_checkbox_step = self
                    .step_checkbox_targets
                    .read()
                    .iter()
                    .find(|(rect, _)| rect.contains(mouse.position))
                    .map(|(_, idx)| *idx);
                if let Some(step_idx) = clicked_checkbox_step {
                    let ids = {
                        let wt = self.active_walkthrough();
                        wt.steps
                            .get(step_idx)
                            .map(|s| (wt.id.clone(), s.id.clone()))
                    };
                    if let Some((wt_id, step_id)) = ids {
                        self.toggle_step_completed(&wt_id, &step_id);
                    }
                    self.active_step = step_idx;
                    return EventResult::Consumed;
                }
                if let Some(step_idx) = self
                    .step_targets
                    .read()
                    .iter()
                    .find(|(rect, _)| rect.contains(mouse.position))
                    .map(|(_, idx)| *idx)
                {
                    self.active_step = step_idx;
                    return EventResult::Consumed;
                }
                let action = self
                    .hit_targets
                    .read()
                    .iter()
                    .find(|(rect, _)| rect.contains(mouse.position))
                    .map(|(_, action)| action.clone());
                match action {
                    Some(action) => {
                        if let WelcomeAction::Command(cmd) = &action {
                            let active_step_idx = self.active_step;
                            let matched_ids = {
                                let active_wt = self.active_walkthrough_mut();
                                if let Some(step) = active_wt.steps.get_mut(active_step_idx) {
                                    if step.description_md.contains(cmd.as_str()) {
                                        step.completed = true;
                                        Some((active_wt.id.clone(), step.id.clone()))
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            };
                            if let Some((wt_id, step_id)) = matched_ids {
                                self.completed_steps
                                    .entry(wt_id)
                                    .or_default()
                                    .insert(step_id);
                                self.persist_completion_if_bound();
                            }
                        }
                        self.last_action = Some(action);
                        EventResult::Consumed
                    }
                    None => EventResult::Ignored,
                }
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_ext_host::manifest::WalkthroughStepContribution;
    use rustcode_platform::render::MouseEvent;
    use rustcode_platform::storage::InMemoryStorageBackend;

    #[test]
    fn test_welcome_lists_recent_folders_and_reports_clicks() {
        let mut view = WelcomeView::new(vec![PathBuf::from("/work/demo")]);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 700.0);
        let mut scene = Scene::new();
        view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_ui(),
            &mut scene,
        );
        assert!(scene.contains_text("Recent"));
        let (rect, action) = view.link_targets().pop().unwrap();
        assert_eq!(action, WelcomeAction::OpenRecent(PathBuf::from("/work/demo")));

        let click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(rect.min_x() + 2.0, rect.min_y() + 2.0),
            MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&click, bounds), EventResult::Consumed);
        assert_eq!(view.take_last_action(), Some(action));
    }

    #[test]
    fn test_welcome_walkthrough_renders_rich_markdown_and_dispatches_command_links() {
        let mut view = WelcomeView::new(Vec::new());
        let bounds = Rect::from_xywh(0.0, 0.0, 960.0, 720.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Walkthroughs"));
        assert!(scene.contains_text("Get Started with RustCode"));
        assert!(scene.contains_text("Color Themes"));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("Themes") && r.bold));

        // Clicking a walkthrough Markdown command link dispatches that command and marks the step complete.
        let icon_theme_rect = view
            .link_targets()
            .into_iter()
            .find_map(|(rect, act)| match act {
                WelcomeAction::Command(cmd) if cmd == "workbench.action.selectIconTheme" => {
                    Some(rect)
                }
                _ => None,
            })
            .expect("walkthrough should expose clickable selectIconTheme link");
        let click_pt = Point::new(icon_theme_rect.min_x() + 2.0, icon_theme_rect.min_y() + 2.0);
        assert_eq!(view.cursor_shape_at(click_pt), CursorShape::Pointer);
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(click_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            view.take_last_action(),
            Some(WelcomeAction::Command(
                "workbench.action.selectIconTheme".to_string()
            ))
        );
        assert!(view.walkthrough.steps[0].completed);

        // Clicking step 2 header (outside its checkbox zone) switches active step and renders its rich Markdown code block.
        let step2_rect = view
            .step_targets
            .read()
            .iter()
            .find(|(_, idx)| *idx == 2)
            .map(|(r, _)| *r)
            .expect("expected step 2 header target");
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(
                    Point::new(step2_rect.min_x() + 40.0, step2_rect.min_y() + 4.0),
                    MouseButton::Left
                )),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(view.active_step, 2);
        let mut scene2 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene2);
        assert!(scene2.contains_text("Welcome to RustCode"));
    }

    #[test]
    fn test_welcome_clone_open_workspace_recent_workspaces_and_startup_checkbox() {
        let tmp = std::env::temp_dir().join(format!("rustcode_welcome_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let settings_path = tmp.join("settings.json");
        std::fs::write(&settings_path, "{\n  // preserve user comment\n  \"editor.tabSize\": 4\n}\n")
            .unwrap();

        let ws_file = PathBuf::from("/work/monorepo.code-workspace");
        let folder = PathBuf::from("/work/crate-a");
        let mut view = WelcomeView::new(vec![ws_file.clone(), folder.clone()]);

        let config = ConfigurationService::new();
        config
            .update(
                STARTUP_EDITOR_SETTING,
                Value::String("welcomePage".to_string()),
                ConfigurationTarget::User,
            )
            .unwrap();
        view.bind_configuration(config.clone(), Some(settings_path.clone()));
        assert!(view.show_on_startup);

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 760.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Start section includes Clone Git Repository and Open Workspace actions.
        assert!(scene.contains_text("Clone Git Repository"));
        assert!(scene.contains_text("Open Workspace"));
        assert!(scene.contains_text("monorepo.code-workspace (Workspace)"));
        assert!(scene.contains_text("Show welcome page on startup"));

        let clone_rect = view
            .link_targets()
            .into_iter()
            .find_map(|(r, a)| match a {
                WelcomeAction::Command(c) if c == "git.clone" => Some(r),
                _ => None,
            })
            .expect("expected git.clone start link");
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(clone_rect.min_x() + 4.0, clone_rect.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.take_last_action(),
            Some(WelcomeAction::Command("git.clone".to_string()))
        );

        let open_ws_rect = view
            .link_targets()
            .into_iter()
            .find_map(|(r, a)| match a {
                WelcomeAction::Command(c) if c == "workbench.action.openWorkspace" => Some(r),
                _ => None,
            })
            .expect("expected openWorkspace start link");
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(open_ws_rect.min_x() + 4.0, open_ws_rect.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.take_last_action(),
            Some(WelcomeAction::Command(
                "workbench.action.openWorkspace".to_string()
            ))
        );

        // Clicking "Show welcome page on startup" updates workbench.startupEditor -> "none"
        // and writes comment-preserving JSONC to disk.
        let cb_rect = view
            .startup_checkbox_rect()
            .expect("expected startup checkbox rect");
        let cb_pt = Point::new(cb_rect.min_x() + 5.0, cb_rect.min_y() + 5.0);
        assert_eq!(view.cursor_shape_at(cb_pt), CursorShape::Pointer);
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(cb_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(!view.show_on_startup);
        assert_eq!(
            config.get(STARTUP_EDITOR_SETTING),
            Some(Value::String("none".to_string()))
        );
        let disk_settings = std::fs::read_to_string(&settings_path).unwrap();
        assert!(disk_settings.contains("// preserve user comment"));
        assert!(disk_settings.contains("\"workbench.startupEditor\": \"none\""));

        // Re-toggling turns it back to "welcomePage".
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(cb_pt, MouseButton::Left)),
            bounds,
        );
        assert!(view.show_on_startup);
        assert_eq!(
            config.get(STARTUP_EDITOR_SETTING),
            Some(Value::String("welcomePage".to_string()))
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_welcome_walkthrough_checklist_persistence_and_extension_markdown_media() {
        let tmp =
            std::env::temp_dir().join(format!("rustcode_walkthrough_ext_{}", std::process::id()));
        let _ = std::fs::create_dir_all(tmp.join("media"));
        std::fs::write(
            tmp.join("media/setup.md"),
            "Install **rust-analyzer** and run `cargo check`.\n\n- [Open Settings](command:workbench.action.openSettings)",
        )
        .unwrap();

        let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
        let mut view = WelcomeView::new(Vec::new());
        view.bind_storage(Arc::clone(&storage));

        // Multiple built-in walkthroughs exist alongside Get Started.
        assert!(view.all_walkthroughs().len() >= 3);
        assert!(view.select_walkthrough("rustcode.gitAndDebug"));
        assert_eq!(view.active_walkthrough().id, "rustcode.gitAndDebug");

        // Register extension-contributed walkthrough with Markdown media asset.
        let contrib = WalkthroughContribution {
            id: "rustSetup".to_string(),
            title: "Rust Extension Setup".to_string(),
            description: Some("Configure Rust tooling".to_string()),
            icon: None,
            when: None,
            featured_for: Vec::new(),
            steps: vec![WalkthroughStepContribution {
                id: "installAnalyzer".to_string(),
                title: "Configure rust-analyzer".to_string(),
                description: Some("Get full IDE support.".to_string()),
                media: Some(json!({ "markdown": "media/setup.md" })),
                completion_events: Vec::new(),
                when: None,
            }],
        };
        view.register_contributed_walkthrough("rust-lang.rust-analyzer", &contrib, Some(&tmp));
        assert!(view.select_walkthrough("rust-lang.rust-analyzer.rustSetup"));

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 760.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Rust Extension Setup"));
        assert!(scene.contains_text("rust-analyzer"));

        // Clicking the step completion checkbox toggles completion and persists to StorageBackend!
        let cb_rect = view
            .step_checkbox_targets
            .read()
            .first()
            .map(|(r, _)| *r)
            .expect("expected step checkbox target");
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(cb_rect.min_x() + 6.0, cb_rect.min_y() + 6.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert!(view.is_step_completed("rust-lang.rust-analyzer.rustSetup", "installAnalyzer"));
        assert_eq!(
            view.completed_step_count("rust-lang.rust-analyzer.rustSetup"),
            (1, 1)
        );

        // Fresh WelcomeView bound to the same storage restores completion state even after
        // extension walkthroughs are re-registered!
        let mut restored = WelcomeView::new(Vec::new());
        restored.bind_storage(Arc::clone(&storage));
        restored.register_contributed_walkthrough("rust-lang.rust-analyzer", &contrib, Some(&tmp));
        assert!(restored.is_step_completed("rust-lang.rust-analyzer.rustSetup", "installAnalyzer"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_welcome_walkthrough_blocks_path_traversal_and_absolute_media_paths() {
        let base = std::env::temp_dir().join(format!(
            "rustcode_walkthrough_sec_{}",
            uuid::Uuid::new_v4()
        ));
        let ext_root = base.join("ext");
        let _ = std::fs::create_dir_all(ext_root.join("media"));
        let secret_file = base.join("secret.md");
        std::fs::write(&secret_file, "TOP_SECRET_DATA").unwrap();
        std::fs::write(ext_root.join("media/ok.md"), "SAFE_EXTENSION_DOC").unwrap();

        let contrib = WalkthroughContribution {
            id: "secTest".to_string(),
            title: "Security Walkthrough".to_string(),
            description: None,
            icon: None,
            when: None,
            featured_for: Vec::new(),
            steps: vec![
                WalkthroughStepContribution {
                    id: "traversal".to_string(),
                    title: "Traversal Attempt".to_string(),
                    description: Some("Base desc".to_string()),
                    media: Some(json!({ "markdown": "../secret.md" })),
                    completion_events: Vec::new(),
                    when: None,
                },
                WalkthroughStepContribution {
                    id: "absolute".to_string(),
                    title: "Absolute Path Attempt".to_string(),
                    description: Some("Base desc".to_string()),
                    media: Some(json!({ "markdown": secret_file.to_string_lossy().to_string() })),
                    completion_events: Vec::new(),
                    when: None,
                },
                WalkthroughStepContribution {
                    id: "safe".to_string(),
                    title: "Safe Asset".to_string(),
                    description: Some("Base desc".to_string()),
                    media: Some(json!({ "markdown": "media/ok.md" })),
                    completion_events: Vec::new(),
                    when: None,
                },
            ],
        };

        let wt = Walkthrough::from_contribution("pub.ext", &contrib, Some(&ext_root));
        assert!(!wt.steps[0].description_md.contains("TOP_SECRET_DATA"));
        assert!(!wt.steps[1].description_md.contains("TOP_SECRET_DATA"));
        assert!(wt.steps[2].description_md.contains("SAFE_EXTENSION_DOC"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_welcome_small_window_clips_content_above_footer_and_scrolls() {
        use rustcode_platform::render::{SceneNode, ScrollEvent};

        let mut view = WelcomeView::new(vec![
            PathBuf::from("/work/alpha"),
            PathBuf::from("/work/beta"),
            PathBuf::from("/work/gamma"),
        ]);
        // Narrow single-column viewport where the first walkthrough step straddles the footer.
        let bounds = Rect::from_xywh(0.0, 0.0, 480.0, 695.0);
        let footer_y = bounds.max_y() - 34.0;
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Every visible non-footer glyph run must be clipped at or above footer_y
        // (matching `wgpu_surface::ClipStack`, where disjoint clips collapse to `Rect::zero()`).
        let mut clips: Vec<Rect> = Vec::new();
        let mut saw_footer_label = false;
        let mut saw_visible_step = false;
        for node in scene.nodes() {
            match node {
                SceneNode::PushClip(r) => {
                    let eff = match clips.last() {
                        Some(prev) => prev.intersect(r).unwrap_or_else(Rect::zero),
                        None => *r,
                    };
                    clips.push(eff);
                }
                SceneNode::PopClip => {
                    assert!(clips.pop().is_some(), "unbalanced PopClip in WelcomeView");
                }
                SceneNode::GlyphRun(run) => {
                    let clip = clips.last().expect("glyph run must be clipped");
                    if !clip.is_finite_positive() {
                        continue;
                    }
                    if run.text == "Show welcome page on startup" || run.text == "✓" {
                        saw_footer_label = true;
                        assert!(clip.min_y() >= footer_y - 0.1);
                    } else {
                        if run.text.contains("Choose your Color & Icon Themes") {
                            saw_visible_step = true;
                        }
                        assert!(
                            clip.max_y() <= footer_y + 0.1,
                            "content glyph {:?} had clip max_y {} crossing footer_y {}",
                            run.text,
                            clip.max_y(),
                            footer_y
                        );
                    }
                }
                _ => {}
            }
        }
        assert!(saw_footer_label);
        assert!(saw_visible_step, "expected first walkthrough step to appear straddling footer");
        assert!(clips.is_empty(), "unclosed PushClip in WelcomeView");

        // All content hit targets stay strictly above footer_y.
        for (r, _) in view.link_targets() {
            assert!(r.max_y() <= footer_y + 0.1, "link target {r:?} crosses footer");
        }
        for (r, _) in view.step_targets.read().iter() {
            assert!(r.max_y() <= footer_y + 0.1, "step target {r:?} crosses footer");
        }
        for (r, _) in view.walkthrough_targets.read().iter() {
            assert!(
                r.max_y() <= footer_y + 0.1,
                "walkthrough pill target {r:?} crosses footer"
            );
        }

        // Scrolling down (-delta_y) brings the lower walkthrough steps into view.
        assert!(*view.max_scroll.read() > 0.0);
        let res = view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(
                Point::new(200.0, 200.0),
                0.0,
                -400.0,
            )),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert!(*view.scroll_top.read() > 0.0);

        let mut scrolled_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scrolled_scene);
        assert!(scrolled_scene.contains_text("Choose your Color & Icon Themes"));
        assert!(scrolled_scene.contains_text("Show welcome page on startup"));
    }
}
