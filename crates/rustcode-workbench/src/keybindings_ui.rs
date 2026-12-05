//! The Keyboard Shortcuts editor: searchable table of commands, keybindings, `when`, and source.
//!
//! Features:
//! - Interactive Record-Keys capture mode (`Alt+K` / Record Keys button) supporting layout-independent
//!   scan codes (`[KeyA]`, `[Slash]`) and N-key chords (`ctrl+k ctrl+c`).
//! - Inline `when` clause editor with live fail-closed syntax validation via
//!   `rustcode_base::context_key::ContextKeyExpr::parse`.
//! - `-command` unbinding ("Remove Keybinding") and "Reset Keybinding" persisted via
//!   comment-preserving JSONC edits (`jsonc_edit`).
//! - VS Code search filter tags: `@source:user`/`default`/`extension`, `@keybinding:"ctrl+k"`,
//!   `@command:<id>`, `@when:<expr>`, `@samekeybinding:<chord>`.

use parking_lot::RwLock;
use rustcode_base::context_key::ContextKeyExpr;
use rustcode_platform::configuration::{
    jsonc_edit::{self, FormattingOptions, JsonPathSegment},
    strip_json_comments,
};
use rustcode_platform::keybindings::{us_key_to_scan_code, KeyChord, KeyCombo};
use rustcode_platform::render::{
    EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, KeyEvent, MouseButton, Point, Quad,
    Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const KEYBINDINGS_URI: &str = "rustcode://keybindings";

const ROW_H: f32 = 22.0;
/// Title, search box, action buttons, and column headings above the rows.
const HEADER_H: f32 = 84.0;
/// Column headings and the fraction of the width where each column starts.
const COLUMNS: [(&str, f32); 4] = [
    ("Command", 0.0),
    ("Keybinding", 0.40),
    ("When", 0.60),
    ("Source", 0.90),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeybindingRow {
    pub command: String,
    pub title: String,
    pub keys: String,
    pub when: String,
    pub source: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeybindingsUiAction {
    Rebind(String),
    Reset(String),
}

/// Extended Keyboard Shortcuts actions (kept separate from [`KeybindingsUiAction`] to preserve
/// backwards compatibility with existing exhaustive matches).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeybindingsExtendedAction {
    /// Persist a `-command` unbinding entry to `keybindings.json`.
    RemoveKeybinding {
        command: String,
        keys: String,
        when: String,
    },
    /// Remove user keybindings & `-command` unbindings for `command`.
    ResetKeybinding { command: String },
    /// Persist a newly captured chord (including scan codes `[KeyA]` or N-key chords).
    SetKeybinding {
        command: String,
        keys: String,
        when: Option<String>,
    },
    /// Persist a validated `when` clause change.
    SetWhenClause {
        command: String,
        keys: String,
        when: Option<String>,
    },
}

/// Parsed VS Code keybindings search query supporting `@source:`, `@keybinding:`,
/// `@command:`, `@when:`, and `@samekeybinding:`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedKeybindingQuery {
    pub sources: Vec<String>,
    pub keybindings: Vec<String>,
    pub commands: Vec<String>,
    pub whens: Vec<String>,
    pub same_keybinding: Option<String>,
    pub free_terms: Vec<String>,
}

/// Tokenize a keybindings search string preserving `"quoted values"` (e.g. `@keybinding:"ctrl+k ctrl+c"`).
fn tokenize_quoted_query(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn unquote_filter_val(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn normalize_chord_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(chord) = KeyChord::parse(trimmed) {
        chord.to_display_string().to_ascii_lowercase()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

impl ParsedKeybindingQuery {
    pub fn parse(raw: &str) -> Self {
        let mut parsed = Self::default();
        for tok in tokenize_quoted_query(raw) {
            let lower = tok.to_ascii_lowercase();
            if let Some(val) = lower.strip_prefix("@source:") {
                let u = unquote_filter_val(val);
                if !u.is_empty() {
                    parsed.sources.push(u);
                }
            } else if let Some(val) = tok
                .strip_prefix("@keybinding:")
                .or_else(|| tok.strip_prefix("@KEYBINDING:"))
            {
                let u = unquote_filter_val(val);
                if !u.is_empty() {
                    parsed.keybindings.push(u);
                }
            } else if lower.starts_with("@keybinding:") {
                let u = unquote_filter_val(&tok["@keybinding:".len()..]);
                if !u.is_empty() {
                    parsed.keybindings.push(u);
                }
            } else if lower.starts_with("@command:") {
                let u = unquote_filter_val(&tok["@command:".len()..]).to_ascii_lowercase();
                if !u.is_empty() {
                    parsed.commands.push(u);
                }
            } else if lower.starts_with("@when:") {
                let u = unquote_filter_val(&tok["@when:".len()..]).to_ascii_lowercase();
                if !u.is_empty() {
                    parsed.whens.push(u);
                }
            } else if lower.starts_with("@samekeybinding:") {
                let u = unquote_filter_val(&tok["@samekeybinding:".len()..]);
                parsed.same_keybinding = Some(u);
            } else if lower == "@samekeybinding" {
                parsed.same_keybinding = Some(String::new());
            } else {
                let u = unquote_filter_val(&lower);
                if !u.is_empty() {
                    parsed.free_terms.push(u);
                }
            }
        }
        parsed
    }
}

/// Fail-closed validation of a `when` clause using Wave 1's [`ContextKeyExpr::parse`].
/// Empty / whitespace-only strings are valid (meaning "no `when` condition").
pub fn validate_when_clause(expr: &str) -> Result<(), String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    ContextKeyExpr::parse(trimmed)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

// ── Comment-preserving JSONC persistence helpers ─────────────────────────────

fn ensure_array_doc(text: &str, options: &FormattingOptions) -> Result<(String, Vec<Value>), String> {
    let stripped = strip_json_comments(text);
    if stripped.trim().is_empty() {
        let base = if text.trim().is_empty() {
            "[]\n".to_string()
        } else {
            let mut combined = text.to_string();
            if !combined.ends_with('\n') && !combined.ends_with('\r') {
                combined.push_str(&options.eol);
            }
            combined.push_str("[]");
            combined.push_str(&options.eol);
            combined
        };
        return Ok((base, Vec::new()));
    }
    let parsed: Value = serde_json::from_str(&stripped)
        .map_err(|e| format!("Failed to parse keybindings.json: {e}"))?;
    let Some(elements) = parsed.as_array() else {
        return Err("keybindings.json root must be a JSON array".to_string());
    };
    Ok((text.to_string(), elements.clone()))
}

fn finalize_eol(mut text: String, options: &FormattingOptions) -> String {
    if !text.is_empty() && !text.ends_with('\n') && !text.ends_with('\r') {
        text.push_str(&options.eol);
    }
    text
}

/// Comment-preserving `-command` unbinding ("Remove Keybinding") in `keybindings.json`.
///
/// Removes any positive user entry matching `(command, keys)` and appends a `-<command>`
/// negation rule `{ "key": keys, "command": "-<command>", ... }` so default/extension
/// keybindings are cleanly unbound without touching comments.
pub fn remove_keybinding_jsonc(
    text: &str,
    command: &str,
    keys: &str,
    when: Option<&str>,
) -> Result<String, String> {
    let cmd = command.trim().trim_start_matches('-');
    if cmd.is_empty() {
        return Err("Command ID must not be empty".to_string());
    }
    let options = FormattingOptions::detect(text);
    let (mut current, elements) = ensure_array_doc(text, &options)?;

    // Remove existing positive user binding(s) for this command+key
    let norm_target_key = normalize_chord_key(keys);
    let remove_indices: Vec<usize> = elements
        .iter()
        .enumerate()
        .filter_map(|(idx, val)| {
            let c = val.get("command").and_then(Value::as_str)?;
            let k = val.get("key").and_then(Value::as_str).unwrap_or("");
            if c == cmd && (norm_target_key.is_empty() || normalize_chord_key(k) == norm_target_key)
            {
                Some(idx)
            } else {
                None
            }
        })
        .collect();
    for idx in remove_indices.into_iter().rev() {
        current = jsonc_edit::modify_jsonc(&current, &[JsonPathSegment::Index(idx)], None, &options)?;
    }

    if !keys.trim().is_empty() {
        let neg_cmd = format!("-{cmd}");
        let mut entry = serde_json::Map::new();
        entry.insert("key".to_string(), json!(keys.trim()));
        entry.insert("command".to_string(), json!(neg_cmd));
        if let Some(w) = when.map(str::trim).filter(|w| !w.is_empty()) {
            entry.insert("when".to_string(), json!(w));
        }
        current = jsonc_edit::insert_jsonc_array_element(
            &current,
            &[],
            usize::MAX,
            &Value::Object(entry),
            &options,
        )?;
    }

    Ok(finalize_eol(current, &options))
}

/// Comment-preserving "Reset Keybinding" in `keybindings.json`.
///
/// Removes all user overrides AND `-command` unbindings targeting `command`.
pub fn reset_keybinding_jsonc(text: &str, command: &str) -> Result<String, String> {
    let cmd = command.trim().trim_start_matches('-');
    if cmd.is_empty() {
        return Err("Command ID must not be empty".to_string());
    }
    let options = FormattingOptions::detect(text);
    let stripped = strip_json_comments(text);
    if stripped.trim().is_empty() {
        return Ok(text.to_string());
    }
    let (mut current, elements) = ensure_array_doc(text, &options)?;
    let neg_cmd = format!("-{cmd}");
    let remove_indices: Vec<usize> = elements
        .iter()
        .enumerate()
        .filter_map(|(idx, val)| {
            let c = val.get("command").and_then(Value::as_str)?;
            (c == cmd || c == neg_cmd).then_some(idx)
        })
        .collect();
    for idx in remove_indices.into_iter().rev() {
        current = jsonc_edit::modify_jsonc(&current, &[JsonPathSegment::Index(idx)], None, &options)?;
    }
    Ok(finalize_eol(current, &options))
}

/// Comment-preserving update of a keybinding's `when` clause in `keybindings.json`
/// with fail-closed `ContextKeyExpr::parse` validation.
pub fn update_when_clause_jsonc(
    text: &str,
    command: &str,
    keys: &str,
    when: Option<&str>,
) -> Result<String, String> {
    let cmd = command.trim();
    if cmd.is_empty() {
        return Err("Command ID must not be empty".to_string());
    }
    let when_trimmed = when.map(str::trim).filter(|s| !s.is_empty());
    if let Some(w) = when_trimmed {
        validate_when_clause(w)?;
    }

    let options = FormattingOptions::detect(text);
    let (mut current, elements) = ensure_array_doc(text, &options)?;
    let norm_keys = normalize_chord_key(keys);

    let existing_idx = elements.iter().position(|val| {
        let c = val.get("command").and_then(Value::as_str);
        let k = val.get("key").and_then(Value::as_str).unwrap_or("");
        c == Some(cmd) && (norm_keys.is_empty() || normalize_chord_key(k) == norm_keys)
    });

    if let Some(idx) = existing_idx {
        let val_opt = when_trimmed.map(|w| json!(w));
        current = jsonc_edit::modify_jsonc(
            &current,
            &[
                JsonPathSegment::Index(idx),
                JsonPathSegment::Key("when".to_string()),
            ],
            val_opt.as_ref(),
            &options,
        )?;
    } else {
        let mut entry = serde_json::Map::new();
        entry.insert("key".to_string(), json!(keys.trim()));
        entry.insert("command".to_string(), json!(cmd));
        if let Some(w) = when_trimmed {
            entry.insert("when".to_string(), json!(w));
        }
        current = jsonc_edit::insert_jsonc_array_element(
            &current,
            &[],
            usize::MAX,
            &Value::Object(entry),
            &options,
        )?;
    }
    Ok(finalize_eol(current, &options))
}

/// Comment-preserving bind/rebind of a keybinding (supports scan codes `[KeyA]` and N-key chords).
pub fn set_keybinding_jsonc(
    text: &str,
    command: &str,
    keys: &str,
    when: Option<&str>,
) -> Result<String, String> {
    let cmd = command.trim();
    if cmd.is_empty() {
        return Err("Command ID must not be empty".to_string());
    }
    if keys.trim().is_empty() {
        return reset_keybinding_jsonc(text, cmd);
    }
    if KeyChord::parse(keys).is_none() {
        return Err(format!("Invalid keybinding chord: '{keys}'"));
    }
    let when_trimmed = when.map(str::trim).filter(|s| !s.is_empty());
    if let Some(w) = when_trimmed {
        validate_when_clause(w)?;
    }

    let options = FormattingOptions::detect(text);
    let (mut current, elements) = ensure_array_doc(text, &options)?;
    if let Some(idx) = elements
        .iter()
        .position(|v| v.get("command").and_then(Value::as_str) == Some(cmd))
    {
        current = jsonc_edit::modify_jsonc(
            &current,
            &[
                JsonPathSegment::Index(idx),
                JsonPathSegment::Key("key".to_string()),
            ],
            Some(&json!(keys.trim())),
            &options,
        )?;
        if let Some(w) = when_trimmed {
            current = jsonc_edit::modify_jsonc(
                &current,
                &[
                    JsonPathSegment::Index(idx),
                    JsonPathSegment::Key("when".to_string()),
                ],
                Some(&json!(w)),
                &options,
            )?;
        }
    } else {
        let mut entry = serde_json::Map::new();
        entry.insert("key".to_string(), json!(keys.trim()));
        entry.insert("command".to_string(), json!(cmd));
        if let Some(w) = when_trimmed {
            entry.insert("when".to_string(), json!(w));
        }
        current = jsonc_edit::insert_jsonc_array_element(
            &current,
            &[],
            usize::MAX,
            &Value::Object(entry),
            &options,
        )?;
    }
    Ok(finalize_eol(current, &options))
}

#[derive(Debug, Clone, PartialEq)]
enum KeybindingsHitTarget {
    RecordKeysButton(Rect),
    ScanCodeToggle(Rect),
    EditWhenButton(Rect),
    RemoveButton(Rect),
    ResetButton(Rect),
    Row { rect: Rect, index: usize },
}

#[derive(Default)]
pub struct KeybindingsView {
    rows: Vec<KeybindingRow>,
    query: String,
    selected: usize,
    first_visible: usize,
    /// Active Record-Keys capture mode (`Alt+K` or Record Keys button).
    pub record_keys_mode: bool,
    /// When `true`, Record-Keys emits layout-independent scan codes (`[KeyA]`, `[Slash]`).
    pub record_use_scan_codes: bool,
    /// Multi-key chord sequence captured while in Record-Keys mode.
    pub recorded_chords: Vec<KeyCombo>,
    /// Inline `when` clause editor active state for the currently selected row.
    pub editing_when: bool,
    pub when_editor_buffer: String,
    pub when_validation_error: Option<String>,
    /// Optional `keybindings.json` path for direct comment-preserving persistence.
    pub keybindings_path: Option<PathBuf>,
    hit_targets: RwLock<Vec<KeybindingsHitTarget>>,
    last_action: Option<KeybindingsUiAction>,
    last_extended_action: Option<KeybindingsExtendedAction>,
}

impl KeybindingsView {
    pub fn with_keybindings_path(mut self, path: PathBuf) -> Self {
        self.keybindings_path = Some(path);
        self
    }

    pub fn set_keybindings_path(&mut self, path: Option<PathBuf>) {
        self.keybindings_path = path;
    }

    pub fn set_rows(&mut self, rows: Vec<KeybindingRow>) {
        self.rows = rows;
        self.selected = self.selected.min(self.filtered().len().saturating_sub(1));
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.selected = 0;
        self.first_visible = 0;
    }

    pub fn take_last_action(&mut self) -> Option<KeybindingsUiAction> {
        self.last_action.take()
    }

    pub fn take_extended_action(&mut self) -> Option<KeybindingsExtendedAction> {
        self.last_extended_action.take()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Toggle Record-Keys capture mode (`Alt+K` / Record Keys button).
    pub fn toggle_record_keys(&mut self) {
        self.record_keys_mode = !self.record_keys_mode;
        self.recorded_chords.clear();
        if self.record_keys_mode {
            self.editing_when = false;
        }
    }

    /// Capture a single key press (optionally with an explicit hardware scan code like `"KeyA"`
    /// or `"[KeyA]"`) into the multi-key chord sequence and update `@keybinding:"..."` filter.
    pub fn record_key_press(&mut self, key: &KeyEvent, hardware_scan_code: Option<&str>) {
        let combo = if let Some(sc) = hardware_scan_code.filter(|s| !s.trim().is_empty()) {
            KeyCombo::from_scan_code(key.modifiers, sc).unwrap_or_else(|| key.to_key_combo())
        } else if self.record_use_scan_codes {
            let logical = key.key.as_key_str();
            if let Some(sc) = us_key_to_scan_code(&logical) {
                KeyCombo::from_scan_code(key.modifiers, &sc).unwrap_or_else(|| key.to_key_combo())
            } else {
                key.to_key_combo()
            }
        } else {
            key.to_key_combo()
        };

        // Keep at most 4 chords per sequence
        if self.recorded_chords.len() >= 4 {
            self.recorded_chords.clear();
        }
        self.recorded_chords.push(combo);
        let formatted = self.recorded_chord_string();
        self.query = format!("@keybinding:\"{formatted}\"");
        self.selected = 0;
        self.first_visible = 0;
    }

    /// Format the currently recorded multi-key chord sequence (e.g. `"Ctrl+K Ctrl+C"` or `"Ctrl+[KeyA]"`).
    pub fn recorded_chord_string(&self) -> String {
        self.recorded_chords
            .iter()
            .map(KeyCombo::to_display_string)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Open the inline `when` clause editor prefilled with the selected row's `when` expression.
    pub fn begin_edit_when(&mut self) -> bool {
        let Some(row) = self.selected_row().cloned() else {
            return false;
        };
        self.record_keys_mode = false;
        self.editing_when = true;
        self.when_editor_buffer = row.when;
        self.when_validation_error = validate_when_clause(&self.when_editor_buffer).err();
        true
    }

    /// Update the inline `when` clause editor buffer and run live fail-closed syntax validation.
    pub fn set_when_editor_text(&mut self, text: impl Into<String>) {
        self.when_editor_buffer = text.into();
        self.when_validation_error = validate_when_clause(&self.when_editor_buffer).err();
    }

    /// Commit the inline `when` clause editor if syntax is valid. Returns `Err` if invalid.
    pub fn commit_when_editor(&mut self) -> Result<(), String> {
        if let Err(err) = validate_when_clause(&self.when_editor_buffer) {
            self.when_validation_error = Some(err.clone());
            return Err(err);
        }
        let Some(row) = self.selected_row().cloned() else {
            self.editing_when = false;
            return Ok(());
        };
        let new_when = self.when_editor_buffer.trim().to_string();
        let when_opt = (!new_when.is_empty()).then_some(new_when.clone());

        if let Some(path) = self.keybindings_path.clone() {
            Self::mutate_keybindings_file(&path, |txt| {
                update_when_clause_jsonc(txt, &row.command, &row.keys, when_opt.as_deref())
            })?;
        }
        if let Some(target_row) = self
            .rows
            .iter_mut()
            .find(|r| r.command == row.command && r.keys == row.keys)
        {
            target_row.when = new_when;
            target_row.source = "User";
        }
        self.last_extended_action = Some(KeybindingsExtendedAction::SetWhenClause {
            command: row.command,
            keys: row.keys,
            when: when_opt,
        });
        self.editing_when = false;
        self.when_validation_error = None;
        Ok(())
    }

    /// Unbind (`-command`) the selected keybinding and persist cleanly to `keybindings.json`.
    pub fn remove_selected_keybinding(&mut self) -> Result<bool, String> {
        let Some(row) = self.selected_row().cloned() else {
            return Ok(false);
        };
        let when_opt = (!row.when.trim().is_empty()).then_some(row.when.as_str());
        if let Some(path) = self.keybindings_path.clone() {
            Self::mutate_keybindings_file(&path, |txt| {
                remove_keybinding_jsonc(txt, &row.command, &row.keys, when_opt)
            })?;
        }
        if let Some(target_row) = self
            .rows
            .iter_mut()
            .find(|r| r.command == row.command && r.keys == row.keys)
        {
            target_row.keys.clear();
            target_row.source = "User";
        }
        self.last_extended_action = Some(KeybindingsExtendedAction::RemoveKeybinding {
            command: row.command,
            keys: row.keys,
            when: row.when,
        });
        Ok(true)
    }

    /// Reset the selected keybinding (removing user bindings and `-command` unbindings).
    pub fn reset_selected_keybinding(&mut self) -> Result<bool, String> {
        let Some(row) = self.selected_row().cloned() else {
            return Ok(false);
        };
        if let Some(path) = self.keybindings_path.clone() {
            Self::mutate_keybindings_file(&path, |txt| reset_keybinding_jsonc(txt, &row.command))?;
        }
        self.last_action = Some(KeybindingsUiAction::Reset(row.command.clone()));
        self.last_extended_action = Some(KeybindingsExtendedAction::ResetKeybinding {
            command: row.command,
        });
        Ok(true)
    }

    fn mutate_keybindings_file(
        path: &Path,
        op: impl FnOnce(&str) -> Result<String, String>,
    ) -> Result<(), String> {
        let existing = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("Failed to read '{}': {e}", path.display())),
        };
        let updated = op(&existing)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;
            }
        }
        std::fs::write(path, updated.as_bytes())
            .map_err(|e| format!("Failed to write '{}': {e}", path.display()))
    }

    /// Filter rows honoring VS Code `@source:`, `@keybinding:`, `@command:`, `@when:`,
    /// `@samekeybinding:`, and free-text terms across Command, Keybinding, When, and Source.
    pub fn filtered(&self) -> Vec<&KeybindingRow> {
        let parsed = ParsedKeybindingQuery::parse(&self.query);

        // Precompute duplicate keybinding counts when `@samekeybinding:` is empty
        let duplicate_chords: HashMap<String, usize> =
            if parsed.same_keybinding.as_deref() == Some("") {
                let mut counts = HashMap::new();
                for r in &self.rows {
                    let norm = normalize_chord_key(&r.keys);
                    if !norm.is_empty() {
                        *counts.entry(norm).or_insert(0) += 1;
                    }
                }
                counts
            } else {
                HashMap::new()
            };

        self.rows
            .iter()
            .filter(|row| {
                if !parsed.sources.is_empty() {
                    let src_l = row.source.to_ascii_lowercase();
                    if !parsed.sources.iter().any(|s| src_l == *s || src_l.contains(s)) {
                        return false;
                    }
                }
                if !parsed.commands.is_empty() {
                    let cmd_l = row.command.to_ascii_lowercase();
                    if !parsed.commands.iter().all(|c| cmd_l.contains(c)) {
                        return false;
                    }
                }
                if !parsed.whens.is_empty() {
                    let when_l = row.when.to_ascii_lowercase();
                    if !parsed.whens.iter().all(|w| when_l.contains(w)) {
                        return false;
                    }
                }
                if !parsed.keybindings.is_empty() {
                    let row_norm = normalize_chord_key(&row.keys);
                    let row_raw = row.keys.to_ascii_lowercase();
                    let matched = parsed.keybindings.iter().all(|kb| {
                        let kb_norm = normalize_chord_key(kb);
                        (!kb_norm.is_empty() && row_norm.contains(&kb_norm))
                            || row_raw.contains(&kb.to_ascii_lowercase())
                    });
                    if !matched {
                        return false;
                    }
                }
                if let Some(ref same_kb) = parsed.same_keybinding {
                    let row_norm = normalize_chord_key(&row.keys);
                    if same_kb.is_empty() {
                        if row_norm.is_empty()
                            || duplicate_chords.get(&row_norm).copied().unwrap_or(0) < 2
                        {
                            return false;
                        }
                    } else {
                        let target_norm = normalize_chord_key(same_kb);
                        if row_norm.is_empty() || row_norm != target_norm {
                            return false;
                        }
                    }
                }
                for term in &parsed.free_terms {
                    let matched = [&row.title, &row.command, &row.keys, &row.when]
                        .iter()
                        .any(|text| text.to_lowercase().contains(term))
                        || row.source.to_ascii_lowercase().contains(term);
                    if !matched {
                        return false;
                    }
                }
                true
            })
            .collect()
    }

    fn selected_row(&self) -> Option<&KeybindingRow> {
        self.filtered().get(self.selected).copied()
    }

    fn selected_command(&self) -> Option<String> {
        self.selected_row().map(|row| row.command.clone())
    }

    fn visible_rows(bounds: Rect) -> usize {
        (((bounds.height() - HEADER_H) / ROW_H).floor().max(1.0)) as usize
    }

    fn select(&mut self, index: usize, bounds: Rect) {
        let count = self.filtered().len();
        self.selected = index.min(count.saturating_sub(1));
        let visible = Self::visible_rows(bounds);
        if self.selected < self.first_visible {
            self.first_visible = self.selected;
        } else if self.selected >= self.first_visible + visible {
            self.first_visible = self.selected + 1 - visible;
        }
    }

    fn handle_key(&mut self, key: &KeyEvent, bounds: Rect) -> EventResult {
        // Alt+K toggles Record-Keys capture mode (VS Code shortcut)
        if key.modifiers.alt
            && !key.modifiers.ctrl
            && !key.modifiers.meta
            && matches!(key.key, KeyCode::Char('k') | KeyCode::Char('K'))
        {
            self.toggle_record_keys();
            return EventResult::Consumed;
        }

        // Inline `when` clause editor keyboard handling
        if self.editing_when {
            match key.key {
                KeyCode::Escape => {
                    self.editing_when = false;
                    self.when_validation_error = None;
                    return EventResult::Consumed;
                }
                KeyCode::Enter => {
                    let _ = self.commit_when_editor();
                    return EventResult::Consumed;
                }
                KeyCode::Backspace => {
                    self.when_editor_buffer.pop();
                    self.when_validation_error = validate_when_clause(&self.when_editor_buffer).err();
                    return EventResult::Consumed;
                }
                KeyCode::Space if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta => {
                    self.when_editor_buffer.push(' ');
                    self.when_validation_error = validate_when_clause(&self.when_editor_buffer).err();
                    return EventResult::Consumed;
                }
                _ => {
                    if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta {
                        if let Some(txt) = key.text.as_deref().filter(|t| !t.chars().any(char::is_control)) {
                            self.when_editor_buffer.push_str(txt);
                            self.when_validation_error =
                                validate_when_clause(&self.when_editor_buffer).err();
                            return EventResult::Consumed;
                        }
                    }
                    return EventResult::Ignored;
                }
            }
        }

        // Interactive Record-Keys capture mode: captures modifiers + key, scan codes, and N-key chords
        if self.record_keys_mode {
            if key.key == KeyCode::Escape && !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta {
                self.record_keys_mode = false;
                return EventResult::Consumed;
            }
            self.record_key_press(key, None);
            return EventResult::Consumed;
        }

        if key.modifiers.ctrl || key.modifiers.alt || key.modifiers.meta {
            return EventResult::Ignored;
        }
        match key.key {
            KeyCode::ArrowUp => self.select(self.selected.saturating_sub(1), bounds),
            KeyCode::ArrowDown => self.select(self.selected + 1, bounds),
            KeyCode::Enter => {
                self.last_action = self.selected_command().map(KeybindingsUiAction::Rebind);
            }
            KeyCode::Delete => {
                let _ = self.reset_selected_keybinding();
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.select(0, bounds);
            }
            _ => {
                let Some(text) = key.text.as_deref().filter(|t| !t.chars().any(char::is_control))
                else {
                    return EventResult::Ignored;
                };
                self.query.push_str(text);
                self.select(0, bounds);
            }
        }
        EventResult::Consumed
    }
}

fn cell(scene: &mut Scene, text: &str, rect: Rect, font: &FontMetrics, color: Rgba) {
    scene.push_clip(rect);
    scene.push_finite_text(
        GlyphRun::new(
            text.to_string(),
            Point::new(rect.min_x(), rect.min_y() + 2.0),
            rect,
            color,
            font.font_size,
        )
        .with_font_metrics(font),
    );
    scene.pop_clip();
}

impl View for KeybindingsView {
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
        scene.push_clip(bounds);
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));
        let x = bounds.min_x() + 16.0;
        let width = (bounds.width() - 32.0).max(120.0);
        let mut hits = Vec::new();

        // Title + inline toolbar actions
        cell(
            scene,
            "Keyboard Shortcuts  (Alt+K Record Keys, Enter rebind, Delete reset)",
            Rect::from_xywh(x, bounds.min_y() + 8.0, (width - 260.0).max(80.0), ROW_H),
            font,
            theme.editor_foreground,
        );

        let mut btn_right = x + width;
        let btn_y = bounds.min_y() + 6.0;
        let btn_h = 20.0;
        let draw_btn = |scene: &mut Scene, right: &mut f32, label: &str, active: bool| -> Rect {
            let bw = (font.text_width_sized(label, font.font_size * 0.82) + 12.0).max(46.0);
            let bx = (*right - bw).max(x);
            let r = Rect::from_xywh(bx, btn_y, bw, btn_h);
            scene.push_finite_quad(
                Quad::new(r)
                    .with_background(if active {
                        theme.chrome.option_active_bg
                    } else {
                        theme.widgets.button_secondary_bg
                    })
                    .with_border(
                        if active {
                            theme.chrome.option_active_border
                        } else {
                            theme.panel_border
                        },
                        1.0,
                    )
                    .with_corner_radius(3.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    label.to_string(),
                    Point::new(r.min_x() + 6.0, r.min_y() + 2.0),
                    r,
                    if active {
                        theme.chrome.option_active_fg
                    } else {
                        theme.chrome.button_secondary_fg
                    },
                    font.font_size * 0.82,
                )
                .with_font_metrics(font),
            );
            *right = bx - 4.0;
            r
        };

        let reset_r = draw_btn(scene, &mut btn_right, "Reset", false);
        let remove_r = draw_btn(scene, &mut btn_right, "Remove", false);
        let when_r = draw_btn(scene, &mut btn_right, "Edit When", self.editing_when);
        let scan_r = draw_btn(scene, &mut btn_right, "[Scan]", self.record_use_scan_codes);
        let rec_r = draw_btn(scene, &mut btn_right, "Record Keys", self.record_keys_mode);
        hits.push(KeybindingsHitTarget::ResetButton(reset_r));
        hits.push(KeybindingsHitTarget::RemoveButton(remove_r));
        hits.push(KeybindingsHitTarget::EditWhenButton(when_r));
        hits.push(KeybindingsHitTarget::ScanCodeToggle(scan_r));
        hits.push(KeybindingsHitTarget::RecordKeysButton(rec_r));

        // Search input (or inline `when` clause editor with live fail-closed error feedback)
        let search = Rect::from_xywh(x, bounds.min_y() + 32.0, width, 24.0);
        let border_col = if self.editing_when && self.when_validation_error.is_some() {
            theme.editor_error_foreground
        } else if self.record_keys_mode || self.editing_when {
            theme.activity_bar_active_border
        } else {
            theme.widgets.input_border
        };
        scene.push_finite_quad(
            Quad::new(search)
                .with_background(theme.widgets.input_bg)
                .with_border(border_col, 1.0),
        );
        if self.editing_when {
            let label = if let Some(err) = &self.when_validation_error {
                format!("when: {}   [Invalid: {}]", self.when_editor_buffer, err)
            } else {
                format!("when: {}", self.when_editor_buffer)
            };
            let col = if self.when_validation_error.is_some() {
                theme.editor_error_foreground
            } else {
                theme.widgets.input_fg
            };
            cell(
                scene,
                &label,
                Rect::from_xywh(x + 6.0, search.min_y() + 2.0, width - 12.0, 20.0),
                font,
                col,
            );
        } else {
            let (search_text, search_color) = if self.record_keys_mode && self.query.is_empty() {
                (
                    "Recording keys — press a chord (Esc to exit)...",
                    theme.activity_bar_active_border,
                )
            } else if self.query.is_empty() {
                (
                    "Search keybindings (@source:user @keybinding:\"ctrl+k\" @command: @when:)",
                    theme.chrome.placeholder_fg,
                )
            } else {
                (self.query.as_str(), theme.widgets.input_fg)
            };
            cell(
                scene,
                search_text,
                Rect::from_xywh(x + 6.0, search.min_y() + 2.0, width - 12.0, 20.0),
                font,
                search_color,
            );
        }

        let heading_y = bounds.min_y() + HEADER_H - ROW_H;
        let column = |index: usize, y: f32| {
            let start = x + COLUMNS[index].1 * width;
            let end = COLUMNS.get(index + 1).map_or(1.0, |c| c.1) * width + x;
            Rect::from_xywh(start, y, (end - start - 8.0).max(0.0), ROW_H)
        };
        for (index, (heading, _)) in COLUMNS.iter().enumerate() {
            cell(
                scene,
                heading,
                column(index, heading_y),
                font,
                theme.chrome.description_fg,
            );
        }

        let filtered = self.filtered();
        let visible = Self::visible_rows(bounds);
        for (index, row) in filtered
            .iter()
            .enumerate()
            .skip(self.first_visible)
            .take(visible)
        {
            let y = bounds.min_y() + HEADER_H + (index - self.first_visible) as f32 * ROW_H;
            let row_rect = Rect::from_xywh(x, y, width, ROW_H);
            if index == self.selected {
                scene.push_finite_quad(
                    Quad::new(row_rect).with_background(theme.list_active_selection_bg),
                );
            }
            let values = [
                row.title.as_str(),
                row.keys.as_str(),
                row.when.as_str(),
                row.source,
            ];
            for (column_index, value) in values.iter().enumerate() {
                cell(
                    scene,
                    value,
                    column(column_index, y),
                    font,
                    if index == self.selected {
                        theme.chrome.list_selection_fg
                    } else {
                        theme.editor_foreground
                    },
                );
            }
            hits.push(KeybindingsHitTarget::Row {
                rect: row_rect,
                index,
            });
        }
        theme.push_scrollbar(
            scene,
            Rect::from_xywh(
                bounds.min_x(),
                bounds.min_y() + HEADER_H,
                bounds.width(),
                (bounds.height() - HEADER_H).max(0.0),
            ),
            filtered.len() as f32 * ROW_H,
            self.first_visible as f32 * ROW_H,
        );
        scene.pop_clip();
        *self.hit_targets.write() = hits;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::KeyDown(key) => self.handle_key(key, bounds),
            InputEvent::MouseDown(mouse)
                if mouse.button == MouseButton::Left && bounds.contains(mouse.position) =>
            {
                let targets = self.hit_targets.read().clone();
                for target in targets {
                    match target {
                        KeybindingsHitTarget::RecordKeysButton(r) if r.contains(mouse.position) => {
                            self.toggle_record_keys();
                            return EventResult::Consumed;
                        }
                        KeybindingsHitTarget::ScanCodeToggle(r) if r.contains(mouse.position) => {
                            self.record_use_scan_codes = !self.record_use_scan_codes;
                            return EventResult::Consumed;
                        }
                        KeybindingsHitTarget::EditWhenButton(r) if r.contains(mouse.position) => {
                            self.begin_edit_when();
                            return EventResult::Consumed;
                        }
                        KeybindingsHitTarget::RemoveButton(r) if r.contains(mouse.position) => {
                            let _ = self.remove_selected_keybinding();
                            return EventResult::Consumed;
                        }
                        KeybindingsHitTarget::ResetButton(r) if r.contains(mouse.position) => {
                            let _ = self.reset_selected_keybinding();
                            return EventResult::Consumed;
                        }
                        KeybindingsHitTarget::Row { rect, index }
                            if rect.contains(mouse.position) =>
                        {
                            self.select(index, bounds);
                            if mouse.click_count >= 2 {
                                self.last_action =
                                    self.selected_command().map(KeybindingsUiAction::Rebind);
                            }
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll)
                if bounds.contains(scroll.position) && scroll.delta_y.is_finite() =>
            {
                let last = self
                    .filtered()
                    .len()
                    .saturating_sub(Self::visible_rows(bounds));
                let step = (scroll.delta_y.abs() / ROW_H).ceil() as usize;
                self.first_visible = if scroll.delta_y < 0.0 {
                    (self.first_visible + step).min(last)
                } else {
                    self.first_visible.saturating_sub(step)
                };
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;

    fn row(command: &str, keys: &str) -> KeybindingRow {
        KeybindingRow {
            command: command.to_string(),
            title: command.to_string(),
            keys: keys.to_string(),
            when: String::new(),
            source: "Default",
        }
    }

    #[test]
    fn test_search_filters_and_enter_rebinds_selection() {
        let mut view = KeybindingsView::default();
        view.set_rows(vec![row("alpha.run", "Ctrl+A"), row("beta.run", "Ctrl+B")]);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let press = |view: &mut KeybindingsView, key: KeyCode| {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(key, Modifiers::none())),
                bounds,
            )
        };

        press(&mut view, KeyCode::Char('b'));
        assert_eq!(view.query(), "b");
        assert_eq!(view.filtered().len(), 1);
        press(&mut view, KeyCode::Enter);
        assert_eq!(
            view.take_last_action(),
            Some(KeybindingsUiAction::Rebind("beta.run".to_string()))
        );
        press(&mut view, KeyCode::Delete);
        assert_eq!(
            view.take_last_action(),
            Some(KeybindingsUiAction::Reset("beta.run".to_string()))
        );

        let mut scene = Scene::new();
        view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_ui(),
            &mut scene,
        );
        assert!(scene.contains_text("beta.run"));
        assert!(!scene.contains_text("alpha.run"));
    }

    #[test]
    fn test_record_keys_chords_scan_codes_and_search_filter_tags() {
        let mut view = KeybindingsView::default();
        view.set_rows(vec![
            KeybindingRow {
                command: "editor.action.commentLine".into(),
                title: "Toggle Line Comment".into(),
                keys: "Ctrl+K Ctrl+C".into(),
                when: "editorTextFocus && !editorReadonly".into(),
                source: "Default",
            },
            KeybindingRow {
                command: "ext.customFormat".into(),
                title: "Custom Format".into(),
                keys: "Ctrl+K Ctrl+C".into(),
                when: "resourceLangId == rust".into(),
                source: "Extension",
            },
            KeybindingRow {
                command: "workbench.action.save".into(),
                title: "File: Save".into(),
                keys: "Ctrl+[KeyS]".into(),
                when: String::new(),
                source: "User",
            },
        ]);
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 400.0);

        // 1. Alt+K enters Record-Keys mode and captures multi-key chord Ctrl+K Ctrl+C
        let alt_k = KeyEvent::new(
            KeyCode::Char('k'),
            Modifiers {
                alt: true,
                ..Modifiers::none()
            },
        );
        view.handle_event(&InputEvent::KeyDown(alt_k), bounds);
        assert!(view.record_keys_mode);

        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        view.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('k'), ctrl)), bounds);
        view.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), ctrl)), bounds);
        assert_eq!(view.query(), "@keybinding:\"Ctrl+K Ctrl+C\"");
        assert_eq!(view.filtered().len(), 2);

        // 2. Scan-code capture `[KeyS]`
        view.toggle_record_keys(); // exit
        view.record_use_scan_codes = true;
        view.toggle_record_keys(); // re-enter
        view.record_key_press(&KeyEvent::new(KeyCode::Char('s'), ctrl), Some("KeyS"));
        assert_eq!(view.query(), "@keybinding:\"Ctrl+[KeyS]\"");
        assert_eq!(view.filtered().len(), 1);
        assert_eq!(view.filtered()[0].command, "workbench.action.save");
        view.toggle_record_keys();

        // 3. @source:, @command:, @when:, @samekeybinding: filter tags
        view.set_query("@source:user");
        assert_eq!(view.filtered().len(), 1);
        assert_eq!(view.filtered()[0].source, "User");

        view.set_query("@source:extension @when:rust");
        assert_eq!(view.filtered().len(), 1);
        assert_eq!(view.filtered()[0].command, "ext.customFormat");

        view.set_query("@command:commentLine");
        assert_eq!(view.filtered().len(), 1);

        view.set_query("@samekeybinding:\"ctrl+k ctrl+c\"");
        assert_eq!(view.filtered().len(), 2);

        view.set_query("@samekeybinding:");
        assert_eq!(view.filtered().len(), 2);
    }

    #[test]
    fn test_when_editor_fail_closed_validation_and_jsonc_remove_reset() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_kb_ui_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let kb_path = dir.join("keybindings.json");
        std::fs::write(
            &kb_path,
            "[\n  // Preserve my comment\n  { \"key\": \"ctrl+s\", \"command\": \"workbench.action.save\" }\n]\n",
        )
        .unwrap();

        let mut view = KeybindingsView::default().with_keybindings_path(kb_path.clone());
        view.set_rows(vec![KeybindingRow {
            command: "editor.action.formatDocument".into(),
            title: "Format Document".into(),
            keys: "Shift+Alt+F".into(),
            when: "editorHasDocumentFormattingProvider".into(),
            source: "Default",
        }]);

        // 1. Inline when editor rejects malformed expression fail-closed
        assert!(view.begin_edit_when());
        view.set_when_editor_text("editorTextFocus && (");
        assert!(view.when_validation_error.is_some());
        assert!(view.commit_when_editor().is_err());

        // Valid expression succeeds and writes comment-preserving JSONC
        view.set_when_editor_text("editorTextFocus && !editorReadonly");
        assert!(view.when_validation_error.is_none());
        assert!(view.commit_when_editor().is_ok());
        let after_when = std::fs::read_to_string(&kb_path).unwrap();
        assert!(after_when.contains("// Preserve my comment"));
        assert!(after_when.contains("editorTextFocus && !editorReadonly"));

        // 2. Remove Keybinding writes `-command` unbinding while preserving comments
        assert!(view.remove_selected_keybinding().unwrap());
        let after_remove = std::fs::read_to_string(&kb_path).unwrap();
        assert!(after_remove.contains("// Preserve my comment"));
        assert!(after_remove.contains("\"-editor.action.formatDocument\""));

        // 3. Reset Keybinding removes both positive and `-command` entries while preserving comments & other entries
        assert!(view.reset_selected_keybinding().unwrap());
        let after_reset = std::fs::read_to_string(&kb_path).unwrap();
        assert!(after_reset.contains("// Preserve my comment"));
        assert!(after_reset.contains("workbench.action.save"));
        assert!(!after_reset.contains("editor.action.formatDocument"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
