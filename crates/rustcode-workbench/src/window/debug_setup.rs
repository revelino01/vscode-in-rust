//! F5 with no launch configuration, and "Create launch.json" / "Add Configuration...", as in
//! VS Code: a `Select debugger` quick pick, then what to run with it, then either start
//! debugging (without touching launch.json) or write a working entry into launch.json.

use super::*;
use crate::debug::debugger_pick::{
    self, ConfigInput, PICK_DEBUGGER, PICK_INSTALL, PICK_MORE_OPTIONS,
};
use rustcode_protocols::dap::LaunchConfiguration;
use serde_json::Value;

/// What the `Select debugger` flow ends with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DebugSetupGoal {
    /// Start a session with the chosen configuration (F5 / Ctrl+F5), launch.json untouched.
    Start { no_debug: bool },
    /// Add the chosen configuration to `.vscode/launch.json` and open it.
    WriteLaunchJson,
}

pub(super) const SELECT_DEBUGGER_PICK_ID: &str = "local:debug.selectDebugger";
pub(super) const SELECT_DEBUG_CONFIG_PICK_ID: &str = "local:debug.selectConfiguration";

impl WorkbenchWindow {
    fn active_language_id(&self) -> Option<String> {
        self.view
            .editor_area
            .active_editor()
            .and_then(|ed| ed.document.as_ref())
            .map(|d| d.read().language_id.clone())
    }

    fn first_workspace_root(&self) -> Option<PathBuf> {
        self.view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.clone())
    }

    /// Re-read `.vscode/launch.json` so F5 sees edits made since the folder was opened.
    /// Leaves the list alone when no launch.json exists or it can't be parsed.
    pub(super) fn reload_launch_configurations(&mut self) {
        if self.view.debug_sidebar.session.is_active {
            return;
        }
        let folders: Vec<(String, PathBuf)> = self
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| (f.name.clone(), f.path.clone()))
            .collect();
        if !folders
            .iter()
            .any(|(_, p)| p.join(".vscode").join("launch.json").is_file())
        {
            return;
        }
        let selected = self
            .view
            .debug_sidebar
            .active_launch_configuration()
            .map(|c| c.name.clone());
        if folders.len() == 1 {
            if self
                .view
                .debug_sidebar
                .load_launch_json(&folders[0].1)
                .is_err()
            {
                return;
            }
        } else {
            let refs: Vec<(&str, &Path)> = folders
                .iter()
                .map(|(n, p)| (n.as_str(), p.as_path()))
                .collect();
            self.view.debug_sidebar.load_workspace_launch_configs(&refs);
        }
        if let Some(name) = selected {
            if let Some(idx) = self
                .view
                .debug_sidebar
                .launch_configurations
                .iter()
                .position(|c| c.name == name)
            {
                self.view.debug_sidebar.select_launch_configuration(idx);
            }
        }
    }

    /// Open VS Code's `Select debugger` quick pick.
    pub(super) fn open_select_debugger(&mut self, goal: DebugSetupGoal) {
        if goal == DebugSetupGoal::WriteLaunchJson && self.first_workspace_root().is_none() {
            self.view.notifications.push_builtin_info(
                "builtin:launchJsonNoFolder",
                "Open a folder to configure debugging in launch.json.",
                &[],
            );
            return;
        }
        // Let debugger extensions activate while the user chooses (VS Code does the same).
        self.queue_activation_event("onDebug");
        self.queue_activation_event("onDebugInitialConfigurations");
        self.queue_activation_event("onDebugDynamicConfigurations");
        let lang = self.active_language_id();
        let lang_name = lang
            .as_deref()
            .map(crate::statusbar::pickers::language_display_name);
        let items = debugger_pick::select_debugger_items(
            &self.view.debug_sidebar.contributed_debuggers,
            lang.as_deref(),
            lang_name.as_deref(),
        );
        self.pending_local_prompt = Some(PendingLocalPrompt::DebugSelectDebuggerPick { goal });
        self.view.prompt_overlay.open_local_quick_pick(
            SELECT_DEBUGGER_PICK_ID,
            None,
            Some("Select debugger".to_string()),
            items,
        );
        self.sync_focus_context_keys();
    }

    pub(super) fn handle_select_debugger_pick(&mut self, goal: DebugSetupGoal, value: &Value) {
        let action = value
            .get("pickAction")
            .and_then(Value::as_str)
            .unwrap_or("");
        if action == PICK_INSTALL {
            let lang = value
                .get("searchText")
                .and_then(Value::as_str)
                .unwrap_or("");
            let query = format!("@category:\"Debuggers\" {lang}").trim().to_string();
            self.view.layout.mutate(|l| {
                l.active_sidebar_view = "extensions".to_string();
                l.sidebar_visible = true;
            });
            self.view.extensions_view.apply_search_query(&query);
            self.view.focused_region = FocusedRegion::Sidebar;
            self.sync_focus_context_keys();
            return;
        }
        let Some(debug_type) = value.get("debugType").and_then(Value::as_str) else {
            return;
        };
        if action != PICK_DEBUGGER && action != PICK_MORE_OPTIONS {
            return;
        }
        self.queue_activation_event(format!("onDebugResolve:{debug_type}"));
        let label = value
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or(debug_type)
            .to_string();
        let contribution = self
            .view
            .debug_sidebar
            .contributed_debuggers
            .iter()
            .find(|d| d.debugger_type == debug_type)
            .cloned();
        let root = self.first_workspace_root();
        let choices = debugger_pick::configuration_choices(
            debug_type,
            &label,
            contribution.as_ref(),
            root.as_deref(),
            action == PICK_MORE_OPTIONS,
        );
        match choices.as_slice() {
            [] => {}
            [only] => {
                self.continue_debug_configuration(goal, only.config.clone(), only.inputs.clone())
            }
            _ => {
                let items: Vec<Value> = choices.iter().map(|c| c.to_pick_item()).collect();
                self.pending_local_prompt =
                    Some(PendingLocalPrompt::DebugSelectConfigPick { goal });
                self.view.prompt_overlay.open_local_quick_pick(
                    SELECT_DEBUG_CONFIG_PICK_ID,
                    None,
                    Some("Select a debug configuration".to_string()),
                    items,
                );
                self.sync_focus_context_keys();
            }
        }
    }

    pub(super) fn handle_debug_config_pick(&mut self, goal: DebugSetupGoal, value: &Value) {
        let config = debugger_pick::config_from_json(value.get("config").unwrap_or(&Value::Null));
        if config.is_empty() {
            return;
        }
        let inputs: Vec<ConfigInput> = value
            .get("inputs")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(ConfigInput::from_json).collect())
            .unwrap_or_default();
        self.continue_debug_configuration(goal, config, inputs);
    }

    /// Ask the next question of the chosen configuration, or finish when none is left.
    pub(super) fn continue_debug_configuration(
        &mut self,
        goal: DebugSetupGoal,
        config: Vec<(String, Value)>,
        remaining: Vec<ConfigInput>,
    ) {
        let Some(next) = remaining.first().cloned() else {
            self.finish_debug_configuration(goal, config);
            return;
        };
        self.pending_local_prompt = Some(PendingLocalPrompt::DebugConfigInput {
            goal,
            config,
            remaining,
        });
        let default = (!next.default.is_empty()).then(|| next.default.clone());
        self.view.prompt_overlay.open_local_input_box(
            "local:debug.configurationInput",
            None,
            Some(next.prompt.clone()),
            default.clone(),
            default,
        );
        self.sync_focus_context_keys();
    }

    pub(super) fn handle_debug_config_input(
        &mut self,
        goal: DebugSetupGoal,
        mut config: Vec<(String, Value)>,
        mut remaining: Vec<ConfigInput>,
        answer: &str,
    ) {
        if remaining.is_empty() {
            return;
        }
        let input = remaining.remove(0);
        if let Err(msg) = debugger_pick::apply_input(&mut config, &input, answer) {
            self.view
                .notifications
                .push_builtin_info("builtin:debugConfigInput", &msg, &[]);
            return;
        }
        self.continue_debug_configuration(goal, config, remaining);
    }

    fn finish_debug_configuration(&mut self, goal: DebugSetupGoal, config: Vec<(String, Value)>) {
        match goal {
            DebugSetupGoal::Start { no_debug } => {
                let parsed = serde_json::from_value::<LaunchConfiguration>(
                    debugger_pick::config_to_object(&config),
                );
                match parsed {
                    Ok(cfg) => {
                        self.pending_dynamic_debug_config = Some(cfg);
                        self.pending_debug_no_debug = no_debug;
                        self.pending_debug_start = true;
                    }
                    Err(e) => self.view.notifications.push_builtin_info(
                        "builtin:debugStart",
                        &format!("Invalid debug configuration: {e}"),
                        &[],
                    ),
                }
            }
            DebugSetupGoal::WriteLaunchJson => self.add_configuration_to_launch_json(&config),
        }
    }

    /// The executable adapter an extension's `DebugAdapterDescriptorFactory` gives for
    /// `cfg.type`: `(command, args, cwd)`, or `None` when no extension answers with one.
    pub(super) async fn ext_debug_adapter_executable(
        &self,
        cfg: &LaunchConfiguration,
    ) -> Option<(String, Vec<String>, Option<PathBuf>)> {
        let bridge = self.language_bridge.clone()?;
        let factories: Vec<String> = bridge
            .debug_manager
            .list_adapter_factories()
            .into_iter()
            .filter(|f| f.debug_type == cfg.adapter_type)
            .map(|f| f.id)
            .collect();
        if factories.is_empty() {
            return None;
        }
        let session = serde_json::json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "type": cfg.adapter_type,
            "name": cfg.name,
            "configuration": serde_json::to_value(cfg).ok()?,
        });
        for fid in factories {
            let Ok(desc) = bridge
                .debug_manager
                .request_create_debug_adapter_descriptor(&bridge.rpc_bridge, &fid, session.clone())
                .await
            else {
                continue;
            };
            let Some(command) = desc
                .get("command")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            else {
                continue;
            };
            let args = desc
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let cwd = desc
                .get("options")
                .and_then(|o| o.get("cwd"))
                .and_then(Value::as_str)
                .map(PathBuf::from);
            return Some((command.to_string(), args, cwd));
        }
        None
    }

    /// Add `config` to the first folder's `.vscode/launch.json` (creating it in VS Code's
    /// layout), open it with the cursor on the new entry, and reload the launch list.
    fn add_configuration_to_launch_json(&mut self, config: &[(String, Value)]) {
        let Some(root) = self.first_workspace_root() else {
            return;
        };
        let path = root.join(".vscode").join("launch.json");
        // Unsaved edits of an open launch.json are kept: start from the editor's text.
        let open_uri = self.view.editor_area.find_open_tab_uri_for_path(&path);
        let current = open_uri
            .as_deref()
            .and_then(|uri| self.view.editor_area.any_editor_for_uri(uri))
            .map(|ed| ed.text())
            .or_else(|| std::fs::read_to_string(&path).ok())
            .filter(|t| !t.trim().is_empty());
        let (text, entry_at) = match current {
            None => {
                let text = debugger_pick::new_launch_json(config);
                let at = text.find("\t\t{").map_or(0, |i| i + 2);
                (text, at)
            }
            Some(existing) => {
                match debugger_pick::insert_configuration_into_launch_json(&existing, config) {
                    Some(done) => done,
                    None => {
                        self.view.notifications.push_builtin_info(
                            "builtin:launchJsonInvalid",
                            "Could not add a configuration: launch.json has no \"configurations\" list.",
                            &[],
                        );
                        self.open_path(&path, false);
                        return;
                    }
                }
            }
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&path, &text) {
            self.view.notifications.push_builtin_info(
                "builtin:launchJsonWrite",
                &format!("Could not write launch.json: {e}"),
                &[],
            );
            return;
        }
        self.open_path(&path, false);
        if open_uri.is_some() {
            self.revert_active_file();
        }
        if let Some(ed) = self.view.editor_area.active_editor_mut() {
            let (line, col) = ed.buffer.read().offset_to_position(entry_at);
            ed.jump_to_position_and_unfold(Position::new(line, col));
        }
        self.view.focused_region = FocusedRegion::Editor;
        self.reload_launch_configurations();
        self.sync_focus_context_keys();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn submit_pick(win: &mut WorkbenchWindow, label: &str) {
        let prompt = win
            .view
            .prompt_overlay
            .active_prompt()
            .expect("a quick pick is open");
        let items = match prompt.kind {
            crate::notifications::ActivePromptKind::QuickPick { items, .. } => items,
            other => panic!("expected a quick pick, got {other:?}"),
        };
        let value = items
            .into_iter()
            .find(|i| i.get("label").and_then(Value::as_str) == Some(label))
            .unwrap_or_else(|| panic!("no row {label}"));
        win.handle_local_prompt_action(PromptUiAction::SubmitQuickPick {
            id: String::new(),
            value,
        });
    }

    fn pick_labels(win: &WorkbenchWindow) -> Vec<String> {
        match win.view.prompt_overlay.active_prompt().map(|p| p.kind) {
            Some(crate::notifications::ActivePromptKind::QuickPick { items, .. }) => items
                .iter()
                .filter(|i| i.get("kind").is_none())
                .filter_map(|i| i.get("label").and_then(Value::as_str).map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn window_with_python_debugger(root: &Path) -> WorkbenchWindow {
        let mut win = WorkbenchWindow::default();
        win.view.workspace.add_folder(root.to_path_buf(), None);
        win.view.debug_sidebar.register_contributed_debuggers(&[
            rustcode_ext_host::manifest::DebuggerContribution {
                debugger_type: "debugpy".to_string(),
                label: Some("Python Debugger".to_string()),
                languages: vec!["python".to_string()],
                ..Default::default()
            },
        ]);
        let file = root.join("app.py");
        std::fs::write(&file, "print('hi')\n").unwrap();
        win.open_path(&file, false);
        win
    }

    /// Hand-test notes T1: F5 with nothing configured asks which debugger to use, then what
    /// to run, and starts the current file without writing launch.json.
    #[test]
    fn f5_without_configuration_selects_debugger_and_starts_current_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut win = window_with_python_debugger(dir.path());
        win.handle_builtin_command_effects("workbench.action.debug.start");
        assert!(!win.pending_debug_start);
        assert_eq!(
            pick_labels(&win),
            vec![
                "Python Debugger",
                "More Node.js options...",
                "Install an extension for Python...",
            ]
        );
        submit_pick(&mut win, "Python Debugger");
        let second = pick_labels(&win);
        assert_eq!(
            &second[..],
            &[
                "Python File",
                "Python File with Arguments",
                "Module",
                "Remote Attach"
            ]
        );
        submit_pick(&mut win, "Python File");
        assert!(win.pending_debug_start);
        assert!(!win.pending_debug_no_debug);
        let cfg = win
            .pending_dynamic_debug_config
            .clone()
            .expect("dynamic config");
        assert_eq!(cfg.adapter_type, "debugpy");
        assert_eq!(cfg.program.as_deref(), Some("${file}"));
        assert!(!dir.path().join(".vscode/launch.json").exists());
    }

    #[test]
    fn module_choice_asks_for_the_module_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut win = window_with_python_debugger(dir.path());
        win.handle_builtin_command_effects("workbench.action.debug.run");
        submit_pick(&mut win, "Python Debugger");
        submit_pick(&mut win, "Module");
        assert!(!win.pending_debug_start);
        win.handle_local_prompt_action(PromptUiAction::SubmitInputBox {
            id: String::new(),
            value: "mypkg.cli".to_string(),
        });
        assert!(win.pending_debug_start);
        assert!(win.pending_debug_no_debug);
        let cfg = win.pending_dynamic_debug_config.clone().unwrap();
        assert_eq!(cfg.extra["module"], "mypkg.cli");
    }

    /// Hand-test notes T2: Create launch.json asks for the debugger and writes a working entry
    /// into the existing empty list, which F5 then uses.
    #[test]
    fn create_launch_json_writes_the_chosen_debugger_entry() {
        let dir = tempfile::tempdir().unwrap();
        let vscode = dir.path().join(".vscode");
        std::fs::create_dir_all(&vscode).unwrap();
        std::fs::write(
            vscode.join("launch.json"),
            "{\n\t\"version\": \"0.2.0\",\n\t\"configurations\": []\n}\n",
        )
        .unwrap();
        let mut win = window_with_python_debugger(dir.path());
        win.view.notifications.push_builtin_info(
            parity_commands::DEBUG_NOT_CONFIGURED_ID,
            "x",
            &[parity_commands::DEBUG_CREATE_LAUNCH_JSON],
        );
        win.handle_builtin_command_effects("debug.addConfiguration");
        submit_pick(&mut win, "Python Debugger");
        submit_pick(&mut win, "Python File");
        let written = std::fs::read_to_string(vscode.join("launch.json")).unwrap();
        let parsed = rustcode_protocols::dap::parse_launch_json(&written).unwrap();
        assert_eq!(parsed.configurations.len(), 1);
        let cfg = &parsed.configurations[0];
        assert_eq!(cfg.name, "Python Debugger: Current File");
        assert_eq!(cfg.adapter_type, "debugpy");
        assert_eq!(cfg.request, "launch");
        assert_eq!(cfg.program.as_deref(), Some("${file}"));
        assert_eq!(cfg.extra["console"], "integratedTerminal");
        assert_eq!(win.view.debug_sidebar.launch_configurations.len(), 1);
        assert!(win.pending_dynamic_debug_config.is_none());

        // F5 now runs that entry instead of asking again.
        win.handle_builtin_command_effects("workbench.action.debug.start");
        assert!(win.pending_debug_start);
    }

    #[test]
    fn create_launch_json_for_node_writes_launch_program() {
        let dir = tempfile::tempdir().unwrap();
        let mut win = WorkbenchWindow::default();
        win.view
            .workspace
            .add_folder(dir.path().to_path_buf(), None);
        let file = dir.path().join("index.js");
        std::fs::write(&file, "console.log(1)\n").unwrap();
        win.open_path(&file, false);
        win.handle_builtin_command_effects("workbench.action.debug.configure");
        submit_pick(&mut win, "Node.js");
        let written = std::fs::read_to_string(dir.path().join(".vscode/launch.json")).unwrap();
        assert!(written.contains("\"version\": \"0.2.0\""));
        let parsed = rustcode_protocols::dap::parse_launch_json(&written).unwrap();
        let cfg = &parsed.configurations[0];
        assert_eq!(cfg.adapter_type, "node");
        assert_eq!(cfg.name, "Launch Program");
        assert_eq!(cfg.program.as_deref(), Some("${file}"));
        assert_eq!(cfg.extra["skipFiles"], json!(["<node_internals>/**"]));
    }
}
