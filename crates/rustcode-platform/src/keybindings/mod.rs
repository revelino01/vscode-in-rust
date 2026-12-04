//! Keybinding service supporting multi-chords and VS Code `when` clauses.

use parking_lot::RwLock;
use rustcode_base::context_key::{ContextKeyExpr, ContextKeyService};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Modifiers {
    pub fn none() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyCombo {
    pub modifiers: Modifiers,
    pub key: String, // lowercase normalized: "p", "f1", "enter", "backspace"
}

impl KeyCombo {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }

        // Special case for "+" or keys ending with "++" (e.g. "ctrl++")
        if s == "+" {
            return Some(Self {
                modifiers: Modifiers::none(),
                key: "+".to_string(),
            });
        }

        let (mod_part, key_part) = if let Some(prefix) = s.strip_suffix("++") {
            (prefix, "+")
        } else {
            let parts: Vec<&str> = s.rsplitn(2, '+').collect();
            if parts.len() == 2 {
                (parts[1], parts[0])
            } else {
                ("", parts[0])
            }
        };

        let mut modifiers = Modifiers::none();
        if !mod_part.is_empty() {
            for part in mod_part.split('+').map(|p| p.trim()).filter(|p| !p.is_empty()) {
                let lower = part.to_ascii_lowercase();
                match lower.as_str() {
                    "ctrl" | "control" => modifiers.ctrl = true,
                    "shift" => modifiers.shift = true,
                    "alt" | "opt" | "option" => modifiers.alt = true,
                    "cmd" | "command" | "meta" | "win" => modifiers.meta = true,
                    _ => {}
                }
            }
        }

        let key = key_part.trim().to_ascii_lowercase();
        if key.is_empty() {
            None
        } else {
            Some(Self { modifiers, key })
        }
    }

    pub fn to_display_string(&self) -> String {
        let mut parts = Vec::new();
        if self.modifiers.ctrl {
            parts.push("Ctrl");
        }
        if self.modifiers.shift {
            parts.push("Shift");
        }
        if self.modifiers.alt {
            parts.push("Alt");
        }
        if self.modifiers.meta {
            parts.push("Cmd");
        }
        let key_display = match self.key.as_str() {
            " " => "Space".to_string(),
            k if k.len() == 1 => k.to_ascii_uppercase(),
            k => {
                let mut c = k.chars();
                match c.next() {
                    None => String::new(),
                    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                }
            }
        };
        parts.push(&key_display);
        parts.join("+")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub first: KeyCombo,
    pub second: Option<KeyCombo>,
}

impl KeyChord {
    pub fn parse(s: &str) -> Option<Self> {
        let chords: Vec<&str> = s.split_whitespace().collect();
        if chords.is_empty() {
            return None;
        }

        let first = KeyCombo::parse(chords[0])?;
        let second = if chords.len() > 1 {
            Some(KeyCombo::parse(chords[1])?)
        } else {
            None
        };

        Some(Self { first, second })
    }

    pub fn to_display_string(&self) -> String {
        match &self.second {
            Some(sec) => format!("{} {}", self.first.to_display_string(), sec.to_display_string()),
            None => self.first.to_display_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedKeybinding {
    pub chord: KeyChord,
    pub command: String,
    pub args: Option<Value>,
    pub when: Option<ContextKeyExpr>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KeybindingEntryRaw {
    key: String,
    command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    when: Option<String>,
}

#[derive(Clone)]
pub struct KeybindingService {
    /// Built-in default keybindings (lowest priority).
    bindings: Arc<RwLock<Vec<ResolvedKeybinding>>>,
    raw_entries: Arc<RwLock<Vec<KeybindingEntryRaw>>>,
    /// Extension-contributed keybindings (override built-in defaults, overridden by user bindings).
    extension_bindings: Arc<RwLock<Vec<ResolvedKeybinding>>>,
    extension_raw_entries: Arc<RwLock<Vec<KeybindingEntryRaw>>>,
    /// User-configured keybindings (highest priority — always win over extensions & defaults).
    user_bindings: Arc<RwLock<Vec<ResolvedKeybinding>>>,
    user_raw_entries: Arc<RwLock<Vec<KeybindingEntryRaw>>>,
    pending_chord: Arc<RwLock<Option<KeyCombo>>>,
}

impl Default for KeybindingService {
    fn default() -> Self {
        Self::new()
    }
}

fn parse_when_clause(when: Option<&str>) -> Option<ContextKeyExpr> {
    when.map(str::trim)
        .filter(|w| !w.is_empty())
        .and_then(|w| ContextKeyExpr::parse(w).ok())
}

impl KeybindingService {
    pub fn new() -> Self {
        Self {
            bindings: Arc::new(RwLock::new(Vec::new())),
            raw_entries: Arc::new(RwLock::new(Vec::new())),
            extension_bindings: Arc::new(RwLock::new(Vec::new())),
            extension_raw_entries: Arc::new(RwLock::new(Vec::new())),
            user_bindings: Arc::new(RwLock::new(Vec::new())),
            user_raw_entries: Arc::new(RwLock::new(Vec::new())),
            pending_chord: Arc::new(RwLock::new(None)),
        }
    }

    /// Register a single user-priority keybinding.
    pub fn register(&self, binding: ResolvedKeybinding) {
        self.user_raw_entries.write().push(KeybindingEntryRaw {
            key: binding.chord.to_display_string(),
            command: binding.command.clone(),
            args: binding.args.clone(),
            when: None,
        });
        self.user_bindings.write().push(binding);
    }

    /// Register a single user-priority keybinding with optional `when` clause and `args`.
    pub fn register_with_meta(
        &self,
        key: &str,
        command: &str,
        when: Option<&str>,
        args: Option<Value>,
    ) -> bool {
        let command = command.trim();
        if command.is_empty() {
            return false;
        }
        let Some(chord) = KeyChord::parse(key) else {
            return false;
        };
        let parsed_when = parse_when_clause(when);
        let raw_when = when
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(ToString::to_string);
        self.user_raw_entries.write().push(KeybindingEntryRaw {
            key: key.trim().to_string(),
            command: command.to_string(),
            args: args.clone(),
            when: raw_when,
        });
        self.user_bindings.write().push(ResolvedKeybinding {
            chord,
            command: command.to_string(),
            args,
            when: parsed_when,
        });
        true
    }

    /// Register an extension-contributed keybinding (selecting OS-specific `mac`/`win`/`linux`
    /// override when provided, falling back to `key`) into the extension layer beneath user
    /// bindings and above built-in defaults.
    #[allow(clippy::too_many_arguments)]
    pub fn register_extension_keybinding(
        &self,
        key: &str,
        mac: Option<&str>,
        win: Option<&str>,
        linux: Option<&str>,
        command: &str,
        when: Option<&str>,
        args: Option<Value>,
    ) -> bool {
        let _ = (mac, win, linux);
        let selected_key = {
            #[cfg(target_os = "macos")]
            {
                mac.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(key)
            }
            #[cfg(target_os = "windows")]
            {
                win.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(key)
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                linux.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(key)
            }
        };
        let command = command.trim();
        if command.is_empty() {
            return false;
        }
        let Some(chord) = KeyChord::parse(selected_key) else {
            return false;
        };
        let parsed_when = parse_when_clause(when);
        let raw_when = when
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(ToString::to_string);
        self.extension_raw_entries.write().push(KeybindingEntryRaw {
            key: selected_key.trim().to_string(),
            command: command.to_string(),
            args: args.clone(),
            when: raw_when,
        });
        self.extension_bindings.write().push(ResolvedKeybinding {
            chord,
            command: command.to_string(),
            args,
            when: parsed_when,
        });
        true
    }

    /// Remove all extension-contributed keybindings while preserving built-in defaults and user bindings.
    pub fn clear_extension_keybindings(&self) {
        self.extension_bindings.write().clear();
        self.extension_raw_entries.write().clear();
        *self.pending_chord.write() = None;
    }

    fn matches_command_or_alias(candidate: &str, requested: &str) -> bool {
        if candidate == requested {
            return true;
        }
        Self::command_aliases(requested).contains(&candidate)
    }

    fn command_aliases(command: &str) -> &'static [&'static str] {
        match command {
            "workbench.action.toggleSidebarVisibility" | "workbench.action.toggleSidebar" => &[
                "workbench.action.toggleSidebarVisibility",
                "workbench.action.toggleSidebar",
            ],
            "renameFile" | "explorer.rename" => &["renameFile", "explorer.rename"],
            "deleteFile" | "explorer.delete" => &["deleteFile", "explorer.delete"],
            "undo" | "editor.action.undo" => &["undo", "editor.action.undo"],
            "redo" | "editor.action.redo" => &["redo", "editor.action.redo"],
            "editor.action.goToReferences" | "editor.action.referenceSearch.trigger" => &[
                "editor.action.goToReferences",
                "editor.action.referenceSearch.trigger",
            ],
            "workbench.action.debug.continue" | "debug.continue" => {
                &["workbench.action.debug.continue", "debug.continue"]
            }
            "workbench.action.debug.stepOver" | "debug.stepOver" => {
                &["workbench.action.debug.stepOver", "debug.stepOver"]
            }
            _ => &[],
        }
    }

    /// Lookup formatted keybinding display string for a command ID (falling back to canonical aliases).
    pub fn lookup_keybinding(&self, command: &str) -> Option<String> {
        let bindings = self.bindings.read();
        let ext = self.extension_bindings.read();
        let user = self.user_bindings.read();
        if let Some(b) = bindings
            .iter()
            .chain(ext.iter())
            .chain(user.iter())
            .find(|b| b.command == command)
        {
            return Some(b.chord.to_display_string());
        }
        bindings
            .iter()
            .chain(ext.iter())
            .chain(user.iter())
            .find(|b| Self::matches_command_or_alias(&b.command, command))
            .map(|b| b.chord.to_display_string())
    }

    /// The binding that wins for `command` (user > extension > built-in default, last registered within each layer).
    pub fn effective_keybinding(&self, command: &str) -> Option<String> {
        let bindings = self.bindings.read();
        let ext = self.extension_bindings.read();
        let user = self.user_bindings.read();
        if let Some(b) = user
            .iter()
            .rev()
            .chain(ext.iter().rev())
            .chain(bindings.iter().rev())
            .find(|b| b.command == command)
        {
            return Some(b.chord.to_display_string());
        }
        user.iter()
            .rev()
            .chain(ext.iter().rev())
            .chain(bindings.iter().rev())
            .find(|b| Self::matches_command_or_alias(&b.command, command))
            .map(|b| b.chord.to_display_string())
    }

    /// The `when` clause of the winning binding for `command` (with alias fallback).
    pub fn when_clause(&self, command: &str) -> Option<String> {
        let entries = self.raw_entries.read();
        let ext = self.extension_raw_entries.read();
        let user = self.user_raw_entries.read();
        if let Some(e) = user
            .iter()
            .rev()
            .chain(ext.iter().rev())
            .chain(entries.iter().rev())
            .find(|e| e.command == command)
        {
            return e.when.clone();
        }
        user.iter()
            .rev()
            .chain(ext.iter().rev())
            .chain(entries.iter().rev())
            .find(|e| Self::matches_command_or_alias(&e.command, command))
            .and_then(|e| e.when.clone())
    }

    /// Export currently loaded keybindings as a JSON array matching `keybindings.json`.
    pub fn export_json(&self) -> Value {
        let entries = self.raw_entries.read();
        let ext = self.extension_raw_entries.read();
        let user = self.user_raw_entries.read();
        let mut combined = Vec::with_capacity(entries.len() + ext.len() + user.len());
        combined.extend(entries.iter().cloned());
        combined.extend(ext.iter().cloned());
        combined.extend(user.iter().cloned());
        serde_json::to_value(&combined).unwrap_or_else(|_| Value::Array(Vec::new()))
    }

    /// Replace all loaded keybindings from a JSON string (supports JSONC).
    pub fn replace_from_json(&self, json_str: &str) -> Result<(), String> {
        let (resolved, raw) = Self::parse_entries(json_str)?;
        *self.bindings.write() = resolved;
        *self.raw_entries.write() = raw;
        self.extension_bindings.write().clear();
        self.extension_raw_entries.write().clear();
        self.user_bindings.write().clear();
        self.user_raw_entries.write().clear();
        *self.pending_chord.write() = None;
        Ok(())
    }

    /// Clear all registered keybindings across all layers.
    pub fn clear(&self) {
        self.bindings.write().clear();
        self.raw_entries.write().clear();
        self.extension_bindings.write().clear();
        self.extension_raw_entries.write().clear();
        self.user_bindings.write().clear();
        self.user_raw_entries.write().clear();
        *self.pending_chord.write() = None;
    }

    fn parse_entries(json_str: &str) -> Result<(Vec<ResolvedKeybinding>, Vec<KeybindingEntryRaw>), String> {
        let stripped = crate::configuration::strip_json_comments(json_str);
        let entries: Vec<KeybindingEntryRaw> =
            serde_json::from_str(&stripped).map_err(|e| e.to_string())?;
        let mut resolved = Vec::new();
        for raw in &entries {
            if let Some(chord) = KeyChord::parse(&raw.key) {
                let when = parse_when_clause(raw.when.as_deref());
                resolved.push(ResolvedKeybinding {
                    chord,
                    command: raw.command.clone(),
                    args: raw.args.clone(),
                    when,
                });
            }
        }
        Ok((resolved, entries))
    }

    /// Load default keybindings from a JSON string matching VS Code's `keybindings.json` format (supports JSONC).
    pub fn load_keybindings_json(&self, json_str: &str) -> Result<(), String> {
        let (resolved, raw) = Self::parse_entries(json_str)?;
        self.bindings.write().extend(resolved);
        self.raw_entries.write().extend(raw);
        Ok(())
    }

    /// Load user keybindings from a `keybindings.json` file on disk (JSONC-tolerant) into
    /// the highest-priority user layer (always winning over extension & default bindings).
    /// Gracefully ignores missing files by returning `Ok(false)`.
    pub fn load_user_keybindings_from_disk(&self, path: &Path) -> Result<bool, String> {
        match std::fs::read_to_string(path) {
            Ok(content) => {
                let (resolved, raw) = Self::parse_entries(&content)?;
                *self.user_bindings.write() = resolved;
                *self.user_raw_entries.write() = raw;
                *self.pending_chord.write() = None;
                Ok(true)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(format!(
                "Failed to read user keybindings '{}': {}",
                path.display(),
                err
            )),
        }
    }

    /// Update or remove a user keybinding for `command` in `keybindings.json` while
    /// preserving all existing JSONC comments and formatting.
    pub fn save_user_keybinding_to_disk(
        path: &Path,
        command: &str,
        chord: &str,
    ) -> Result<(), String> {
        let existing = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => {
                return Err(format!(
                    "Failed to read user keybindings '{}': {}",
                    path.display(),
                    err
                ));
            }
        };
        let updated =
            crate::configuration::update_keybindings_jsonc(&existing, command, chord)?;
        crate::configuration::atomic_write_text(path, &updated)
    }

    /// Process a key press event, returning `Some((command_id, args))` if a binding triggered,
    /// or `None` if no match or if awaiting the second key of a chord.
    ///
    /// Resolution priority: user bindings > extension bindings > built-in defaults.
    pub fn handle_key_with_args(
        &self,
        key: &KeyCombo,
        context: &ContextKeyService,
    ) -> Option<(String, Option<Value>)> {
        let mut pending = self.pending_chord.write();
        let bindings = self.bindings.read();
        let ext = self.extension_bindings.read();
        let user = self.user_bindings.read();

        if let Some(first_key) = pending.take() {
            let current_chord = KeyChord {
                first: first_key,
                second: Some(key.clone()),
            };

            for binding in user
                .iter()
                .rev()
                .chain(ext.iter().rev())
                .chain(bindings.iter().rev())
            {
                if binding.chord == current_chord {
                    if let Some(ref when) = binding.when {
                        if !when.evaluate(context) {
                            continue;
                        }
                    }
                    return Some((binding.command.clone(), binding.args.clone()));
                }
            }
            return None;
        }

        // Only chords that apply in this context may swallow their first key.
        let is_chord_prefix = user
            .iter()
            .chain(ext.iter())
            .chain(bindings.iter())
            .any(|b| {
                b.chord.second.is_some()
                    && b.chord.first == *key
                    && b.when.as_ref().is_none_or(|when| when.evaluate(context))
            });
        if is_chord_prefix {
            *pending = Some(key.clone());
            return None;
        }

        let single_chord = KeyChord {
            first: key.clone(),
            second: None,
        };

        for binding in user
            .iter()
            .rev()
            .chain(ext.iter().rev())
            .chain(bindings.iter().rev())
        {
            if binding.chord == single_chord {
                if let Some(ref when) = binding.when {
                    if !when.evaluate(context) {
                        continue;
                    }
                }
                return Some((binding.command.clone(), binding.args.clone()));
            }
        }

        None
    }

    /// Process a key press event. Returns Some(command_id) if a binding triggered,
    /// or None if no match or if awaiting the second key of a chord.
    pub fn handle_key(&self, key: &KeyCombo, context: &ContextKeyService) -> Option<String> {
        self.handle_key_with_args(key, context)
            .map(|(command, _)| command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_keymaps_have_no_conflicting_or_shadowed_bindings() {
        for (name, keymap) in [
            (
                "linux",
                include_str!("../../../../resources/default-keymaps/linux.json"),
            ),
            (
                "macos",
                include_str!("../../../../resources/default-keymaps/macos.json"),
            ),
            (
                "windows",
                include_str!("../../../../resources/default-keymaps/windows.json"),
            ),
        ] {
            let (resolved, entries) = KeybindingService::parse_entries(keymap).unwrap();
            assert_eq!(
                resolved.len(),
                entries.len(),
                "{name}: every entry in default keymap must parse as a valid KeyChord"
            );

            // 1. No duplicate (normalized KeyChord, when) pointing to different commands
            let mut seen_exact: std::collections::HashMap<(KeyChord, Option<String>), String> =
                std::collections::HashMap::new();
            // 2. Track every prior binding per normalized KeyChord to catch shadowing:
            //    since handle_key resolves in reverse order, an unconditional binding AFTER
            //    a conditional binding on the same normalized chord completely shadows it!
            let mut seen_chords: std::collections::HashMap<KeyChord, Vec<(Option<String>, String)>> =
                std::collections::HashMap::new();

            for (binding, raw) in resolved.iter().zip(entries.iter()) {
                let exact_key = (binding.chord.clone(), raw.when.clone());
                if let Some(previous) = seen_exact.insert(exact_key, raw.command.clone()) {
                    assert_eq!(
                        previous, raw.command,
                        "{name}: conflicting normalized binding {} ({:?})",
                        raw.key, binding.chord
                    );
                }

                let prior = seen_chords.entry(binding.chord.clone()).or_default();
                if raw.when.is_none() {
                    for (prev_when, prev_cmd) in prior.iter() {
                        assert_eq!(
                            prev_cmd, &raw.command,
                            "{name}: unconditional binding '{}' ({}) shadows earlier '{}' (when={:?})",
                            raw.key, raw.command, prev_cmd, prev_when
                        );
                    }
                }
                prior.push((raw.when.clone(), raw.command.clone()));
            }
        }
    }

    #[test]
    fn test_macos_previously_shadowed_and_output_toggle_bindings_resolve() {
        let mac = KeybindingService::new();
        mac.load_keybindings_json(include_str!(
            "../../../../resources/default-keymaps/linux.json"
        ))
        .unwrap();
        mac.load_keybindings_json(include_str!(
            "../../../../resources/default-keymaps/macos.json"
        ))
        .unwrap();

        let ctx = ContextKeyService::new();
        ctx.set_bool("editorTextFocus", true);
        ctx.set_bool("foldingEnabled", true);

        // 1. editor.fold / editor.unfold resolve on Alt+Cmd+[ / Alt+Cmd+]
        assert_eq!(
            mac.handle_key(&KeyCombo::parse("alt+cmd+[").unwrap(), &ctx)
                .as_deref(),
            Some("editor.fold")
        );
        assert_eq!(
            mac.handle_key(&KeyCombo::parse("alt+cmd+]").unwrap(), &ctx)
                .as_deref(),
            Some("editor.unfold")
        );
        // Shift+Cmd+[ / Shift+Cmd+] remain previousEditor / nextEditor
        assert_eq!(
            mac.handle_key(&KeyCombo::parse("shift+cmd+[").unwrap(), &ctx)
                .as_deref(),
            Some("workbench.action.previousEditor")
        );
        assert_eq!(
            mac.handle_key(&KeyCombo::parse("shift+cmd+]").unwrap(), &ctx)
                .as_deref(),
            Some("workbench.action.nextEditor")
        );

        // 2. Cmd+Shift+F resolves findInFiles (regardless of modifier order)
        assert_eq!(
            mac.handle_key(&KeyCombo::parse("cmd+shift+f").unwrap(), &ctx)
                .as_deref(),
            Some("workbench.action.findInFiles")
        );

        // 3. Cmd+\ splits editor normally, and splits terminal when terminalFocus is true
        assert_eq!(
            mac.handle_key(&KeyCombo::parse("cmd+\\").unwrap(), &ctx)
                .as_deref(),
            Some("workbench.action.splitEditor")
        );
        ctx.set_bool("terminalFocus", true);
        assert_eq!(
            mac.handle_key(&KeyCombo::parse("cmd+\\").unwrap(), &ctx)
                .as_deref(),
            Some("workbench.action.terminal.split")
        );

        // 4. Cmd+Shift+U / Ctrl+Shift+U toggle Output BOTH when closed and when open
        ctx.set_bool("workbench.panel.output.active", false);
        assert_eq!(
            mac.handle_key(&KeyCombo::parse("cmd+shift+u").unwrap(), &ctx)
                .as_deref(),
            Some("workbench.action.output.toggleOutput")
        );
        ctx.set_bool("workbench.panel.output.active", true);
        assert_eq!(
            mac.handle_key(&KeyCombo::parse("cmd+shift+u").unwrap(), &ctx)
                .as_deref(),
            Some("workbench.action.output.toggleOutput")
        );

        let win = KeybindingService::new();
        win.load_keybindings_json(include_str!(
            "../../../../resources/default-keymaps/windows.json"
        ))
        .unwrap();
        ctx.set_bool("workbench.panel.output.active", false);
        assert_eq!(
            win.handle_key(&KeyCombo::parse("ctrl+shift+u").unwrap(), &ctx)
                .as_deref(),
            Some("workbench.action.output.toggleOutput")
        );
        ctx.set_bool("workbench.panel.output.active", true);
        assert_eq!(
            win.handle_key(&KeyCombo::parse("ctrl+shift+u").unwrap(), &ctx)
                .as_deref(),
            Some("workbench.action.output.toggleOutput")
        );
        // Canonical toggleSidebarVisibility and legacy toggleSidebar alias both look up Ctrl+B
        assert_eq!(
            win.lookup_keybinding("workbench.action.toggleSidebarVisibility")
                .as_deref(),
            Some("Ctrl+B")
        );
        assert_eq!(
            win.lookup_keybinding("workbench.action.toggleSidebar")
                .as_deref(),
            Some("Ctrl+B")
        );
    }

    #[test]
    fn test_save_user_keybinding_to_disk_preserves_comments() {
        let dir = std::env::temp_dir().join(format!("rustcode_kb_save_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("keybindings.json");
        std::fs::write(
            &path,
            "[\n  // Keep my custom comment\n  {\n    \"key\": \"ctrl+alt+r\",\n    \"command\": \"workbench.action.reloadWindow\"\n  }\n]\n",
        )
        .unwrap();

        KeybindingService::save_user_keybinding_to_disk(&path, "editor.action.deleteLines", "ctrl+k ctrl+x")
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("// Keep my custom comment"));
        assert!(text.contains("ctrl+k ctrl+x"));

        let svc = KeybindingService::new();
        assert!(svc.load_user_keybindings_from_disk(&path).unwrap());
        assert_eq!(
            svc.lookup_keybinding("editor.action.deleteLines").as_deref(),
            Some("Ctrl+K Ctrl+X")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_keybinding_parsing_and_resolution() {
        let service = KeybindingService::new();
        let context = ContextKeyService::new();

        let json = r#"[
            {
                "key": "ctrl+shift+p",
                "command": "workbench.action.showCommands"
            },
            {
                "key": "ctrl+k ctrl+c",
                "command": "editor.action.addCommentLine",
                "when": "editorTextFocus"
            }
        ]"#;

        service.load_keybindings_json(json).unwrap();

        // Test single keybinding
        let p_combo = KeyCombo::parse("ctrl+shift+p").unwrap();
        let cmd = service.handle_key(&p_combo, &context);
        assert_eq!(cmd, Some("workbench.action.showCommands".to_string()));

        // Test chord: first key should return None
        let k_combo = KeyCombo::parse("ctrl+k").unwrap();
        assert_eq!(service.handle_key(&k_combo, &context), None);

        // Second key without context: when condition fails
        let c_combo = KeyCombo::parse("ctrl+c").unwrap();
        assert_eq!(service.handle_key(&c_combo, &context), None);

        // Second attempt with context active before starting chord
        context.set_bool("editorTextFocus", true);
        assert_eq!(service.handle_key(&k_combo, &context), None);
        let chord_cmd = service.handle_key(&c_combo, &context);
        assert_eq!(chord_cmd, Some("editor.action.addCommentLine".to_string()));
    }

    #[test]
    fn test_keybinding_plus_and_jsonc() {
        let zoom_in = KeyCombo::parse("ctrl++").unwrap();
        assert!(zoom_in.modifiers.ctrl);
        assert_eq!(zoom_in.key, "+");

        let plus_only = KeyCombo::parse("+").unwrap();
        assert_eq!(plus_only.key, "+");
        assert!(!plus_only.modifiers.ctrl);

        // JSONC with comments & trailing comma
        let service = KeybindingService::new();
        let jsonc = r#"[
            // Zoom in
            {
                "key": "ctrl++",
                "command": "workbench.action.zoomIn",
            },
        ]"#;
        service.load_keybindings_json(jsonc).unwrap();
        let ctx = ContextKeyService::new();
        assert_eq!(service.handle_key(&zoom_in, &ctx), Some("workbench.action.zoomIn".to_string()));
    }

    #[test]
    fn test_keybinding_display_string_and_lookup() {
        let service = KeybindingService::new();
        let json = r#"[
            { "key": "ctrl+shift+p", "command": "workbench.action.showCommands" },
            { "key": "ctrl+k ctrl+c", "command": "editor.action.commentLine" }
        ]"#;
        service.load_keybindings_json(json).unwrap();

        assert_eq!(
            service.lookup_keybinding("workbench.action.showCommands"),
            Some("Ctrl+Shift+P".to_string())
        );
        assert_eq!(
            service.lookup_keybinding("editor.action.commentLine"),
            Some("Ctrl+K Ctrl+C".to_string())
        );
        assert_eq!(service.lookup_keybinding("unknown.command"), None);
    }

    #[test]
    fn test_load_user_keybindings_from_disk_and_missing_file() {
        let dir = std::env::temp_dir().join(format!("rustcode_kb_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing_keybindings.json");
        let valid = dir.join("keybindings.json");
        let malformed = dir.join("bad_keybindings.json");

        let service = KeybindingService::new();
        assert!(!service.load_user_keybindings_from_disk(&missing).unwrap());

        std::fs::write(
            &valid,
            r#"[
                // User custom shortcut
                {
                    "key": "ctrl+alt+r",
                    "command": "workbench.action.reloadWindow",
                    "when": "editorTextFocus",
                },
            ]"#,
        )
        .unwrap();
        assert!(service.load_user_keybindings_from_disk(&valid).unwrap());

        let ctx = ContextKeyService::new();
        let combo = KeyCombo::parse("ctrl+alt+r").unwrap();
        assert_eq!(service.handle_key(&combo, &ctx), None);
        ctx.set_bool("editorTextFocus", true);
        assert_eq!(
            service.handle_key(&combo, &ctx),
            Some("workbench.action.reloadWindow".to_string())
        );

        std::fs::write(&malformed, "[ { \"key\": ").unwrap();
        assert!(service.load_user_keybindings_from_disk(&malformed).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_extension_keybindings_args_and_user_override_priority() {
        let svc = KeybindingService::new();
        let ctx = ContextKeyService::new();
        ctx.set_bool("editorTextFocus", true);

        // 1. Built-in default binding on ctrl+alt+k
        svc.load_keybindings_json(
            r#"[{"key": "ctrl+alt+k", "command": "builtin.action"}]"#,
        )
        .unwrap();

        // 2. Extension binding overrides built-in default and carries args + platform key
        assert!(svc.register_extension_keybinding(
            "ctrl+alt+k",
            None,
            None,
            None,
            "ext.overrideAction",
            Some("editorTextFocus"),
            Some(serde_json::json!({ "source": "extension" })),
        ));
        let combo = KeyCombo::parse("ctrl+alt+k").unwrap();
        assert_eq!(
            svc.handle_key_with_args(&combo, &ctx),
            Some((
                "ext.overrideAction".to_string(),
                Some(serde_json::json!({ "source": "extension" }))
            ))
        );
        assert_eq!(
            svc.handle_key(&combo, &ctx),
            Some("ext.overrideAction".to_string())
        );

        // 3. Platform-specific override selects current OS key
        assert!(svc.register_extension_keybinding(
            "ctrl+alt+1",
            Some("cmd+alt+9"),
            Some("ctrl+alt+9"),
            Some("ctrl+alt+8"),
            "ext.platformAction",
            None,
            Some(serde_json::json!(["arg1"])),
        ));
        let expected_os_key = {
            #[cfg(target_os = "macos")]
            {
                "cmd+alt+9"
            }
            #[cfg(target_os = "windows")]
            {
                "ctrl+alt+9"
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                "ctrl+alt+8"
            }
        };
        assert_eq!(
            svc.handle_key_with_args(&KeyCombo::parse(expected_os_key).unwrap(), &ctx),
            Some((
                "ext.platformAction".to_string(),
                Some(serde_json::json!(["arg1"]))
            ))
        );

        // 4. User keybindings.json loaded from disk ALWAYS wins over extension keybindings,
        //    even when an extension registers another binding AFTER user keybindings are loaded!
        let dir = std::env::temp_dir().join(format!("rustcode_kb_prio_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let user_kb = dir.join("keybindings.json");
        std::fs::write(
            &user_kb,
            r#"[
                {
                    "key": "ctrl+alt+k",
                    "command": "user.customAction",
                    "args": { "from": "user" }
                }
            ]"#,
        )
        .unwrap();
        assert!(svc.load_user_keybindings_from_disk(&user_kb).unwrap());

        // Extension registers ANOTHER binding on ctrl+alt+k afterwards
        assert!(svc.register_extension_keybinding(
            "ctrl+alt+k",
            None,
            None,
            None,
            "ext.lateAction",
            None,
            None,
        ));
        // User binding MUST STILL WIN!
        assert_eq!(
            svc.handle_key_with_args(&combo, &ctx),
            Some((
                "user.customAction".to_string(),
                Some(serde_json::json!({ "from": "user" }))
            ))
        );

        // 5. register_with_meta registers user-priority binding with when + args
        assert!(svc.register_with_meta(
            "ctrl+alt+m",
            "user.metaCmd",
            Some("editorTextFocus"),
            Some(serde_json::json!({ "n": 42 })),
        ));
        assert!(svc.register_extension_keybinding(
            "ctrl+alt+m",
            None,
            None,
            None,
            "ext.shadowAttempt",
            None,
            None,
        ));
        let m_combo = KeyCombo::parse("ctrl+alt+m").unwrap();
        assert_eq!(
            svc.handle_key_with_args(&m_combo, &ctx),
            Some((
                "user.metaCmd".to_string(),
                Some(serde_json::json!({ "n": 42 }))
            ))
        );

        // 6. clear_extension_keybindings removes only extension bindings, keeping defaults & user
        svc.clear_extension_keybindings();
        assert_eq!(
            svc.handle_key_with_args(&KeyCombo::parse(expected_os_key).unwrap(), &ctx),
            None
        );
        assert_eq!(
            svc.handle_key_with_args(&m_combo, &ctx),
            Some((
                "user.metaCmd".to_string(),
                Some(serde_json::json!({ "n": 42 }))
            ))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
