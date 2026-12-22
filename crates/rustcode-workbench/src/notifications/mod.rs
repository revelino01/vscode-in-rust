//! Notification toasts, persistent Notification Center drawer (history, Do Not Disturb,
//! progress bars, expandable details, source attribution), modal dialogs, and fuzzy-matched
//! interactive QuickPick / InputBox prompt UI.

use crate::quickinput::render_highlighted_text;
use crate::search::engine::{parse_nucleo_pattern, score_nucleo_match};
use crate::text_input::TextInputState;
use nucleo_matcher::{Config, Matcher as NucleoMatcher};
use parking_lot::RwLock;
use rustcode_ext_host::window::{
    ExtNotificationState, ExtProgressState, ExtPromptKind, ExtPromptState, ExtQuickInputState,
    NotificationSeverity,
};
use rustcode_platform::accessibility::{AccessibleLive, AccessibleNode, AccessibleRole};
use rustcode_platform::os_ux::{ClipboardBackend, InMemoryClipboardBackend};
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, render_ime_preedit, Edges, EventResult,
    FontMetrics, GlyphRun, ImeComposition, InputEvent, KeyCode, KeyEvent, Point, Quad,
    Rect, Rgba, Scene, Shadow, View, WorkbenchThemeStyles,
};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

fn truncate_utf8_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    let end_byte = text
        .char_indices()
        .nth(keep)
        .map(|(idx, _)| idx)
        .unwrap_or(text.len());
    format!("{}...", &text[..end_byte])
}

/// Ids starting with this are confirmation dialogs about unsaved files.
pub const CONFIRM_DIALOG_PREFIX: &str = "builtin:confirm:";
/// The startup question about trusting a folder. As in VS Code it has to be answered:
/// it has no close button and Escape leaves it open.
pub const TRUST_PROMPT_ID: &str = "builtin:workspaceTrustPrompt";

/// What a dialog carries beyond message and buttons.
#[derive(Debug, Clone, Default)]
struct DialogExtras {
    /// A second line in each button, in button order.
    sublabels: Vec<String>,
    /// Checkbox label and whether it is ticked.
    checkbox: Option<(String, bool)>,
}

/// VS Code's Alt shortcuts for the buttons of its save dialogs.
fn button_mnemonic(title: &str) -> Option<char> {
    match title {
        "Save" | "Save All" => Some('s'),
        "Don't Save" => Some('n'),
        _ => None,
    }
}

/// Split `text` into lines no wider than `width`, keeping its own line breaks.
/// Measures `$(icon)` tokens via [`measure_label_width`] so notification labels wrap accurately.
fn wrap_lines(text: &str, width: f32, font: &FontMetrics, size: f32) -> String {
    if !width.is_finite() || width <= 0.0 {
        return text.to_string();
    }
    let fits = |line: &str| measure_label_width(line, font, size) <= width;
    let mut lines: Vec<String> = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let joined = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if fits(&joined) {
                line = joined;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            if fits(word)
                || (word.starts_with("$(")
                    && word.ends_with(')')
                    && word[2..word.len() - 1]
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '~'))
            {
                line = word.to_string();
                continue;
            }
            // A word wider than the container, such as a long file name, breaks anywhere.
            for ch in word.chars() {
                line.push(ch);
                if !fits(&line) && line.chars().count() > 1 {
                    line.pop();
                    lines.push(std::mem::replace(&mut line, ch.to_string()));
                }
            }
        }
        lines.push(line);
    }
    lines.join("\n")
}

/// Render pre-wrapped `\n`-delimited label lines clipped strictly inside `rect`.
fn push_wrapped_label_lines(
    scene: &mut Scene,
    text: &str,
    rect: Rect,
    font: &FontMetrics,
    size: f32,
    line_h: f32,
    color: Rgba,
) {
    if !rect.is_finite_positive() || text.is_empty() {
        return;
    }
    scene.push_clip(rect);
    for (index, line) in text.split('\n').enumerate() {
        let y = rect.min_y() + index as f32 * line_h;
        if y >= rect.max_y() {
            break;
        }
        if line.is_empty() {
            continue;
        }
        let _ = push_label_glyph_runs(
            scene,
            line,
            Point::new(rect.min_x(), y),
            rect,
            font,
            size,
            color,
            false,
            false,
            false,
        );
    }
    scene.pop_clip();
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationUiAction {
    SelectAction { id: String, action_title: String },
    Dismiss { id: String },
}

/// Live progress visualization state attached to a notification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NotificationProgress {
    /// Determinate progress bar in `0.0..=1.0`.
    Determinate(f32),
    /// Indeterminate animated sliding pulse.
    Indeterminate,
}

/// Rich metadata tracked per notification for Notification Center history, DND, progress,
/// expandable detail body, and source attribution.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NotificationMeta {
    pub source: Option<String>,
    pub progress: Option<NotificationProgress>,
    pub expanded: bool,
    pub auto_dismiss_at_ms: Option<u64>,
    pub toast_hidden: bool,
}

/// Persistent Notification Center history entry.
#[derive(Debug, Clone)]
pub struct NotificationHistoryEntry {
    pub notification: ExtNotificationState,
    pub meta: NotificationMeta,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NotificationHitTarget {
    Action { id: String, title: String },
    Dismiss { id: String },
    ToggleExpand { id: String },
    Checkbox { id: String },
    CenterToggleDnd,
    CenterClearAll,
    CenterClose,
    Backdrop,
}

#[derive(Debug, Clone)]
struct NotificationCardLayout {
    id: String,
    severity: NotificationSeverity,
    message: String,
    detail: Option<String>,
    source: Option<String>,
    progress: Option<NotificationProgress>,
    expanded: bool,
    modal: bool,
    card_rect: Rect,
    message_rect: Rect,
    detail_rect: Option<Rect>,
    progress_rect: Option<Rect>,
    source_rect: Option<Rect>,
    expand_rect: Option<Rect>,
    dismiss_rect: Rect,
    action_buttons: Vec<(String, Rect)>,
    sublabels: Vec<String>,
    /// Row, label and state of the dialog's checkbox.
    checkbox: Option<(Rect, String, bool)>,
}

/// Renders non-blocking notification toast stack, persistent Notification Center drawer,
/// and modal notification dialogs.
pub struct NotificationsOverlay {
    notifications: RwLock<Vec<ExtNotificationState>>,
    /// Persistent history retained in Notification Center even after transient toast auto-dismiss
    /// or Do Not Disturb suppression.
    history: RwLock<Vec<NotificationHistoryEntry>>,
    meta_by_id: RwLock<HashMap<String, NotificationMeta>>,
    center_open: RwLock<bool>,
    do_not_disturb: RwLock<bool>,
    center_scroll_top: RwLock<f32>,
    pulse_phase: RwLock<f32>,
    center_hits: RwLock<Vec<(Rect, NotificationHitTarget)>>,
    pub last_action: Option<NotificationUiAction>,
    last_font: RwLock<FontMetrics>,
    /// Dialog id and the button the keyboard is on; other dialogs start at the first.
    focused_button: RwLock<(String, usize)>,
    /// Kept after a dialog closes, so that its checkbox can still be read.
    dialog_extras: RwLock<HashMap<String, DialogExtras>>,
}

impl Default for NotificationsOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl NotificationsOverlay {
    pub fn new() -> Self {
        Self {
            notifications: RwLock::new(Vec::new()),
            history: RwLock::new(Vec::new()),
            meta_by_id: RwLock::new(HashMap::new()),
            center_open: RwLock::new(false),
            do_not_disturb: RwLock::new(false),
            center_scroll_top: RwLock::new(0.0),
            pulse_phase: RwLock::new(0.0),
            center_hits: RwLock::new(Vec::new()),
            last_action: None,
            last_font: RwLock::new(FontMetrics::default_monospace()),
            focused_button: RwLock::new((String::new(), 0)),
            dialog_extras: RwLock::new(HashMap::new()),
        }
    }

    pub fn is_center_open(&self) -> bool {
        *self.center_open.read()
    }

    pub fn open_center(&self) {
        *self.center_open.write() = true;
    }

    pub fn close_center(&self) {
        *self.center_open.write() = false;
    }

    pub fn toggle_center(&self) {
        let mut open = self.center_open.write();
        *open = !*open;
    }

    pub fn is_do_not_disturb(&self) -> bool {
        *self.do_not_disturb.read()
    }

    pub fn set_do_not_disturb(&self, enabled: bool) {
        *self.do_not_disturb.write() = enabled;
    }

    pub fn toggle_do_not_disturb(&self) {
        let mut dnd = self.do_not_disturb.write();
        *dnd = !*dnd;
    }

    /// Attach or update source attribution (e.g. `"rust-analyzer"`) for notification `id`.
    pub fn set_source(&self, id: &str, source: impl Into<String>) {
        let src = source.into();
        let src_opt = (!src.trim().is_empty()).then_some(src);
        {
            let mut map = self.meta_by_id.write();
            map.entry(id.to_string()).or_default().source = src_opt.clone();
        }
        for entry in self.history.write().iter_mut() {
            if entry.notification.id == id {
                entry.meta.source = src_opt.clone();
            }
        }
    }

    /// Set live progress (`Some(0.0..=1.0)` determinate, `None` indeterminate pulse) for `id`.
    pub fn set_progress(&self, id: &str, fraction: Option<f32>) {
        let prog = match fraction {
            Some(f) if f.is_finite() => NotificationProgress::Determinate(f.clamp(0.0, 1.0)),
            _ => NotificationProgress::Indeterminate,
        };
        {
            let mut map = self.meta_by_id.write();
            map.entry(id.to_string()).or_default().progress = Some(prog);
        }
        for entry in self.history.write().iter_mut() {
            if entry.notification.id == id {
                entry.meta.progress = Some(prog);
            }
        }
    }

    /// Advance the indeterminate progress bar pulse animation phase (`0.0..1.0` cyclic).
    pub fn advance_progress_pulse(&self, dt_secs: f32) {
        if dt_secs.is_finite() && dt_secs > 0.0 {
            let mut phase = self.pulse_phase.write();
            *phase = (*phase + dt_secs * 0.75) % 1.0;
        }
    }

    pub fn progress_pulse_phase(&self) -> f32 {
        *self.pulse_phase.read()
    }

    /// Toggle whether detail text is expanded on notification `id`.
    pub fn toggle_expanded(&self, id: &str) {
        let new_state = {
            let mut map = self.meta_by_id.write();
            let entry = map.entry(id.to_string()).or_default();
            entry.expanded = !entry.expanded;
            entry.expanded
        };
        for h in self.history.write().iter_mut() {
            if h.notification.id == id {
                h.meta.expanded = new_state;
            }
        }
    }

    pub fn is_expanded(&self, id: &str) -> bool {
        self.meta_by_id
            .read()
            .get(id)
            .is_some_and(|m| m.expanded)
    }

    /// Configure a transient auto-dismiss timestamp (ms) so the toast hides automatically
    /// at `dismiss_at_ms` while staying preserved inside Notification Center history.
    pub fn set_toast_auto_dismiss(&self, id: &str, dismiss_at_ms: u64) {
        {
            let mut map = self.meta_by_id.write();
            map.entry(id.to_string()).or_default().auto_dismiss_at_ms = Some(dismiss_at_ms);
        }
        for h in self.history.write().iter_mut() {
            if h.notification.id == id {
                h.meta.auto_dismiss_at_ms = Some(dismiss_at_ms);
            }
        }
    }

    /// Auto-dismiss expired transient toasts at `now_ms`, keeping them in Notification Center history.
    pub fn tick_toasts(&self, now_ms: u64) -> usize {
        let mut hidden_count = 0usize;
        let mut map = self.meta_by_id.write();
        let mut hist = self.history.write();
        for h in hist.iter_mut() {
            if !h.notification.modal
                && !h.meta.toast_hidden
                && h.meta.auto_dismiss_at_ms.is_some_and(|t| now_ms >= t)
            {
                h.meta.toast_hidden = true;
                if let Some(m) = map.get_mut(&h.notification.id) {
                    m.toast_hidden = true;
                }
                hidden_count += 1;
            }
        }
        hidden_count
    }

    /// Return all persistent Notification Center history entries.
    pub fn history(&self) -> Vec<NotificationHistoryEntry> {
        self.history.read().clone()
    }

    /// Number of persistent notifications in the Notification Center.
    pub fn history_count(&self) -> usize {
        self.history.read().len()
    }

    /// Clear all non-modal notifications from both transient toasts and Notification Center history.
    pub fn clear_all(&self) {
        self.notifications.write().retain(|n| n.modal);
        self.history.write().retain(|h| h.notification.modal);
        *self.center_scroll_top.write() = 0.0;
    }

    fn record_history(&self, notif: &ExtNotificationState) {
        if notif.modal {
            return;
        }
        let dnd = *self.do_not_disturb.read();
        let meta = {
            let mut map = self.meta_by_id.write();
            let entry = map.entry(notif.id.clone()).or_default();
            if dnd && notif.severity != NotificationSeverity::Error {
                entry.toast_hidden = true;
            }
            entry.clone()
        };
        let mut hist = self.history.write();
        if let Some(existing) = hist.iter_mut().find(|h| h.notification.id == notif.id) {
            existing.notification = notif.clone();
            existing.meta = meta;
        } else {
            hist.push(NotificationHistoryEntry {
                notification: notif.clone(),
                meta,
            });
            if hist.len() > 200 {
                let excess = hist.len() - 200;
                hist.drain(0..excess);
            }
        }
    }

    /// Push a built-in toast notification with optional source attribution (e.g. `"rust-analyzer"`).
    pub fn push_builtin_toast_with_source(
        &self,
        id: &str,
        severity: NotificationSeverity,
        message: &str,
        detail: Option<&str>,
        source: Option<&str>,
        actions: &[&str],
    ) {
        if let Some(src) = source {
            self.set_source(id, src);
        }
        self.push_builtin_notification(id, severity, message, detail, false, actions);
    }

    /// Synchronize active notifications from `ExtHostWindowManager`, deduplicating by ID
    /// and removing any notifications resolved or dismissed externally.
    pub fn sync_notifications(&self, active: &[ExtNotificationState]) {
        let mut seen = HashSet::with_capacity(active.len());
        let mut deduped = Vec::with_capacity(active.len());
        for notif in active {
            if !notif.dismissed && !notif.resolved && seen.insert(notif.id.clone()) {
                self.record_history(notif);
                deduped.push(notif.clone());
            }
        }
        // Preserve built-in and active progress notifications until explicitly dismissed/ended
        for existing in self.notifications.read().iter() {
            if (existing.id.starts_with("builtin:") || existing.id.starts_with("progress:"))
                && !existing.dismissed
                && seen.insert(existing.id.clone())
            {
                deduped.push(existing.clone());
            }
        }
        *self.notifications.write() = deduped;
    }

    /// Synchronize active Notification-location progress entries from `ExtHostWindowManager`.
    pub fn sync_progress(&self, active_progress: &[ExtProgressState]) {
        let mut added_progress: Vec<(ExtNotificationState, NotificationProgress)> = Vec::new();
        {
            let mut guard = self.notifications.write();
            guard.retain(|n| !n.id.starts_with("progress:"));
            for prog in active_progress {
                if prog.completed || prog.cancelled {
                    continue;
                }
                // Location 10 = Window/StatusBar (handled by status bar); 15 = Notification.
                let is_window_loc = prog.location.as_u64() == Some(10)
                    || prog
                        .location
                        .as_str()
                        .is_some_and(|s| s == "10" || s.eq_ignore_ascii_case("window"));
                if is_window_loc {
                    continue;
                }
                let title = prog.title.as_deref().unwrap_or("Working...");
                let detail = match (prog.message.as_deref(), prog.percentage) {
                    (Some(msg), Some(pct)) if !msg.is_empty() => {
                        Some(format!("{msg} ({:.0}%)", pct.clamp(0.0, 100.0)))
                    }
                    (Some(msg), None) if !msg.is_empty() => Some(msg.to_string()),
                    (None, Some(pct)) => Some(format!("{:.0}%", pct.clamp(0.0, 100.0))),
                    _ => None,
                };
                let items = if prog.cancellable {
                    vec![rustcode_ext_host::window::NotificationActionItem {
                        title: "Cancel".to_string(),
                        is_close_affordance: false,
                        raw: serde_json::json!("Cancel"),
                    }]
                } else {
                    Vec::new()
                };
                let notif = ExtNotificationState {
                    id: format!("progress:{}", prog.id),
                    severity: NotificationSeverity::Info,
                    message: title.to_string(),
                    detail,
                    modal: false,
                    items,
                    selected_action: None,
                    dismissed: false,
                    resolved: false,
                };
                let bar = match prog.percentage {
                    Some(pct) if pct.is_finite() => {
                        NotificationProgress::Determinate((pct as f32 / 100.0).clamp(0.0, 1.0))
                    }
                    _ => NotificationProgress::Indeterminate,
                };
                guard.push(notif.clone());
                added_progress.push((notif, bar));
            }
        }
        // Keep history updated with live progress state
        let active_prog_ids: HashSet<String> =
            added_progress.iter().map(|(n, _)| n.id.clone()).collect();
        self.history
            .write()
            .retain(|h| !h.notification.id.starts_with("progress:") || active_prog_ids.contains(&h.notification.id));
        for (notif, bar) in added_progress {
            {
                let mut map = self.meta_by_id.write();
                map.entry(notif.id.clone()).or_default().progress = Some(bar);
            }
            self.record_history(&notif);
        }
    }

    pub fn push_builtin_info(&self, id: &str, message: &str, actions: &[&str]) {
        self.push_builtin_notification(id, NotificationSeverity::Info, message, None, false, actions);
    }

    pub fn push_builtin_toast(
        &self,
        id: &str,
        severity: NotificationSeverity,
        message: &str,
        detail: Option<&str>,
        actions: &[&str],
    ) {
        self.push_builtin_notification(id, severity, message, detail, false, actions);
    }

    pub fn push_builtin_modal(
        &self,
        id: &str,
        severity: NotificationSeverity,
        message: &str,
        detail: Option<&str>,
        actions: &[&str],
    ) {
        self.push_builtin_notification(id, severity, message, detail, true, actions);
    }

    /// Give a dialog button sublabels and an unticked checkbox.
    pub fn set_dialog_extras(&self, id: &str, sublabels: &[&str], checkbox: Option<String>) {
        self.dialog_extras.write().insert(
            id.to_string(),
            DialogExtras {
                sublabels: sublabels.iter().map(|s| (*s).to_string()).collect(),
                checkbox: checkbox.map(|label| (label, false)),
            },
        );
    }

    /// Whether the checkbox of dialog `id` is ticked, or was when it closed.
    pub fn checkbox_checked(&self, id: &str) -> bool {
        self.dialog_extras
            .read()
            .get(id)
            .and_then(|extras| extras.checkbox.as_ref())
            .is_some_and(|(_, checked)| *checked)
    }

    fn toggle_checkbox(&self, id: &str) {
        if let Some((_, checked)) = self
            .dialog_extras
            .write()
            .get_mut(id)
            .and_then(|extras| extras.checkbox.as_mut())
        {
            *checked = !*checked;
        }
    }

    fn push_builtin_notification(
        &self,
        id: &str,
        severity: NotificationSeverity,
        message: &str,
        detail: Option<&str>,
        modal: bool,
        actions: &[&str],
    ) {
        if modal {
            *self.focused_button.write() = (id.to_string(), 0);
        }
        let notif = ExtNotificationState {
            id: id.to_string(),
            severity,
            message: message.to_string(),
            detail: detail.map(str::to_string),
            modal,
            items: actions
                .iter()
                .map(|t| rustcode_ext_host::window::NotificationActionItem {
                    title: (*t).to_string(),
                    is_close_affordance: false,
                    raw: serde_json::json!(*t),
                })
                .collect(),
            selected_action: None,
            dismissed: false,
            resolved: false,
        };
        {
            let mut guard = self.notifications.write();
            guard.retain(|n| n.id != id);
            guard.push(notif.clone());
        }
        self.record_history(&notif);
    }

    pub fn dismiss_local(&self, id: &str) {
        self.remove_local(id);
    }

    pub fn notifications(&self) -> Vec<ExtNotificationState> {
        self.notifications.read().clone()
    }

    pub fn is_empty(&self) -> bool {
        self.notifications.read().is_empty()
    }

    pub fn has_modal(&self) -> bool {
        self.notifications.read().iter().any(|n| n.modal)
    }

    fn remove_local(&self, id: &str) {
        self.notifications.write().retain(|n| n.id != id);
        self.history.write().retain(|h| h.notification.id != id);
        self.meta_by_id.write().remove(id);
    }

    fn focused_button(&self, id: &str) -> usize {
        let focused = self.focused_button.read();
        if focused.0 == id {
            focused.1
        } else {
            0
        }
    }

    /// Keys for the buttons of the topmost modal dialog.
    fn handle_dialog_key(&mut self, key: &KeyEvent) {
        let Some((id, titles)) = self
            .notifications
            .read()
            .iter()
            .rev()
            .find(|n| n.modal)
            .map(|n| {
                let titles: Vec<String> = n.items.iter().map(|i| i.title.clone()).collect();
                (n.id.clone(), titles)
            })
        else {
            return;
        };
        if titles.is_empty() || key.modifiers.ctrl || key.modifiers.meta {
            return;
        }
        let has_checkbox = self
            .dialog_extras
            .read()
            .get(&id)
            .is_some_and(|extras| extras.checkbox.is_some());
        let count = titles.len() + usize::from(has_checkbox);
        let current = self.focused_button(&id).min(count - 1);
        if current == titles.len() && !key.modifiers.alt && key.key == KeyCode::Space {
            self.toggle_checkbox(&id);
            return;
        }
        // Alt is only for the shortcuts: a bare letter must never discard changes.
        let pressed = match key.key {
            KeyCode::Char(c) if key.modifiers.alt && id.starts_with(CONFIRM_DIALOG_PREFIX) => {
                let c = c.to_ascii_lowercase();
                titles.iter().position(|t| button_mnemonic(t) == Some(c))
            }
            KeyCode::Enter | KeyCode::Space if !key.modifiers.alt => {
                (current < titles.len()).then_some(current)
            }
            _ => None,
        };
        if let Some(index) = pressed {
            self.remove_local(&id);
            self.last_action = Some(NotificationUiAction::SelectAction {
                id,
                action_title: titles[index].clone(),
            });
            return;
        }
        if key.modifiers.alt {
            return;
        }
        let next = match key.key {
            KeyCode::Tab if key.modifiers.shift => (current + count - 1) % count,
            KeyCode::ArrowLeft => (current + count - 1) % count,
            KeyCode::Tab | KeyCode::ArrowRight => (current + 1) % count,
            _ => return,
        };
        *self.focused_button.write() = (id, next);
    }

    fn compute_layouts(&self, bounds: Rect, font: &FontMetrics) -> Vec<NotificationCardLayout> {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return Vec::new();
        }
        let list = self.notifications.read();
        if list.is_empty() {
            return Vec::new();
        }

        let mut layouts = Vec::with_capacity(list.len());
        let pad = 10.0f32.min(bounds.width() * 0.1).max(2.0);
        let btn_h = 22.0f32.min(bounds.height().max(0.0));
        let line_h = font.line_height.max(12.0);

        let dnd = *self.do_not_disturb.read();
        let center_open = *self.center_open.read();
        let meta_map = self.meta_by_id.read();

        // Non-modal toast stack from bottom-right upward (hidden while Center drawer is open;
        // DND suppresses non-error transient toasts while keeping them in history)
        let margin_r = 10.0f32.min((bounds.width() * 0.05).max(2.0));
        let margin_b = if bounds.height() > 80.0 { 28.0 } else { 4.0 };
        let toast_w = (360.0f32)
            .min((bounds.width() - margin_r * 2.0).max(0.0))
            .max(bounds.width().min(120.0));
        let toast_x = (bounds.max_x() - toast_w - margin_r).max(bounds.min_x());
        let mut cursor_bottom = (bounds.max_y() - margin_b).max(bounds.min_y());

        if !center_open {
            for notif in list.iter().filter(|n| !n.modal).rev() {
                let meta = meta_map.get(&notif.id).cloned().unwrap_or_default();
                if meta.toast_hidden || (dnd && notif.severity != NotificationSeverity::Error) {
                    continue;
                }
                let has_buttons = !notif.items.is_empty();
                let has_detail = notif.detail.as_deref().is_some_and(|d| !d.is_empty());
                let show_detail = has_detail && meta.expanded;
                let has_progress = meta.progress.is_some();
                let has_source = meta.source.as_deref().is_some_and(|s| !s.is_empty());

                let avail_h = (cursor_bottom - bounds.min_y()).max(0.0);
                if avail_h <= 2.0 {
                    break;
                }
                let horiz_rect = Rect::from_xywh(toast_x, bounds.min_y(), toast_w, avail_h)
                    .clamp_to_bounds(bounds);
                if horiz_rect.width() <= 0.0 {
                    continue;
                }
                let dismiss_w = 20.0f32.min(horiz_rect.width());
                let header_controls_w =
                    dismiss_w + 4.0 + if has_detail { dismiss_w + 2.0 } else { 0.0 };
                let wrap_msg_w = (horiz_rect.width() - pad - header_controls_w - 4.0).max(0.0);
                let wrap_detail_w = (horiz_rect.width() - pad * 2.0).max(0.0);
                let message = wrap_lines(
                    &truncate_utf8_chars(&notif.message, 200),
                    wrap_msg_w,
                    font,
                    font.font_size,
                );
                let detail = notif.detail.as_deref().map(|d| {
                    wrap_lines(
                        &truncate_utf8_chars(d, 400),
                        wrap_detail_w,
                        font,
                        font.font_size * 0.9,
                    )
                });
                let msg_h = message.split('\n').count().max(1) as f32 * line_h;
                let detail_text_h = detail
                    .as_deref()
                    .map_or(line_h, |d| d.split('\n').count().max(1) as f32 * line_h);
                let detail_h = if show_detail { detail_text_h + 4.0 } else { 0.0 };
                let progress_h = if has_progress { 8.0 } else { 0.0 };
                let footer_h = if has_buttons || has_source {
                    6.0 + btn_h
                } else {
                    0.0
                };
                let raw_h = pad + msg_h + detail_h + progress_h + footer_h + pad;
                let toast_h = raw_h.min(avail_h);
                if toast_h <= 2.0 {
                    break;
                }
                let toast_y = (cursor_bottom - toast_h).max(bounds.min_y());
                let card_rect =
                    Rect::from_xywh(toast_x, toast_y, toast_w, toast_h).clamp_to_bounds(bounds);
                if card_rect.width() <= 0.0 || card_rect.height() <= 0.0 {
                    continue;
                }

                let dismiss_size = 20.0f32.min(card_rect.width()).min(card_rect.height());
                let dismiss_rect = Rect::from_xywh(
                    (card_rect.max_x() - dismiss_size - 4.0).max(card_rect.min_x()),
                    card_rect.min_y() + 4.0f32.min(card_rect.height() * 0.25),
                    dismiss_size,
                    dismiss_size,
                )
                .clamp_to_bounds(card_rect);

                let expand_rect = if has_detail {
                    Some(
                        Rect::from_xywh(
                            (dismiss_rect.min_x() - dismiss_size - 2.0).max(card_rect.min_x()),
                            dismiss_rect.min_y(),
                            dismiss_size,
                            dismiss_size,
                        )
                        .clamp_to_bounds(card_rect),
                    )
                } else {
                    None
                };

                let right_header_edge = expand_rect.map_or(dismiss_rect.min_x(), |r| r.min_x());
                let msg_x = (card_rect.min_x() + pad).min(right_header_edge);
                let msg_w = (right_header_edge - msg_x - 4.0).max(0.0);
                let msg_y = card_rect.min_y() + pad.min(card_rect.height() * 0.25);
                let avail_msg_h = (card_rect.max_y() - msg_y - progress_h - footer_h)
                    .max(line_h.min((card_rect.max_y() - msg_y).max(0.0)));
                let msg_rect = Rect::from_xywh(msg_x, msg_y, msg_w, msg_h.min(avail_msg_h))
                    .clamp_to_bounds(card_rect);

                let mut inner_y = msg_rect.max_y();
                let detail_rect = if show_detail {
                    let dy = (inner_y + 2.0).min(card_rect.max_y());
                    let avail_detail_h =
                        (card_rect.max_y() - dy - progress_h - footer_h).max(0.0);
                    let dr = Rect::from_xywh(
                        msg_x,
                        dy,
                        (card_rect.max_x() - msg_x - pad).max(0.0),
                        detail_text_h.min(avail_detail_h),
                    )
                    .clamp_to_bounds(card_rect);
                    inner_y = dr.max_y() + 2.0;
                    Some(dr)
                } else {
                    None
                };

                let progress_rect = if has_progress {
                    let pr = Rect::from_xywh(
                        msg_x,
                        (inner_y + 3.0).min(card_rect.max_y()),
                        (card_rect.max_x() - msg_x - pad).max(0.0),
                        4.0f32.min((card_rect.max_y() - inner_y).max(0.0)),
                    )
                    .clamp_to_bounds(card_rect);
                    inner_y = pr.max_y() + 2.0;
                    Some(pr)
                } else {
                    None
                };

                let mut action_buttons = Vec::new();
                let btn_y = (card_rect.max_y() - pad.min(6.0) - btn_h).max(inner_y + 2.0);
                let actual_btn_h = btn_h.min((card_rect.max_y() - btn_y).max(0.0));
                let mut cur_bx = card_rect.min_x() + pad.min(card_rect.width() * 0.1);
                if has_buttons && actual_btn_h > 0.0 {
                    for item in &notif.items {
                        let bw = (measure_label_width(&item.title, font, font.font_size * 0.9)
                            + 14.0)
                            .max(36.0)
                            .min((card_rect.max_x() - cur_bx - 4.0).max(0.0));
                        if bw <= 4.0 {
                            break;
                        }
                        let br = Rect::from_xywh(cur_bx, btn_y, bw, actual_btn_h)
                            .clamp_to_bounds(card_rect);
                        action_buttons.push((item.title.clone(), br));
                        cur_bx = br.max_x() + 6.0;
                    }
                }

                let source_rect = if has_source && actual_btn_h > 0.0 {
                    let avail = (card_rect.max_x() - cur_bx - pad).max(0.0);
                    (avail > 16.0).then(|| {
                        Rect::from_xywh(cur_bx, btn_y + 2.0, avail, line_h.min(actual_btn_h))
                            .clamp_to_bounds(card_rect)
                    })
                } else {
                    None
                };

                layouts.push(NotificationCardLayout {
                    sublabels: Vec::new(),
                    checkbox: None,
                    id: notif.id.clone(),
                    severity: notif.severity,
                    message,
                    detail,
                    source: meta.source.clone(),
                    progress: meta.progress,
                    expanded: meta.expanded,
                    modal: false,
                    card_rect,
                    message_rect: msg_rect,
                    detail_rect,
                    progress_rect,
                    source_rect,
                    expand_rect,
                    dismiss_rect,
                    action_buttons,
                });

                cursor_bottom = (card_rect.min_y() - 8.0).max(bounds.min_y());
            }
        }
        drop(meta_map);

        // Modal dialog (latest modal notification rendered centered on top)
        if let Some(modal) = list.iter().rev().find(|n| n.modal) {
            let extras = self
                .dialog_extras
                .read()
                .get(&modal.id)
                .cloned()
                .unwrap_or_default();
            let sublabel = |index: usize| extras.sublabels.get(index).map_or("", String::as_str);
            let button_width = |index: usize, title: &str| {
                let title_w = measure_label_width(title, font, font.font_size * 0.9);
                let sub_w = measure_label_width(sublabel(index), font, font.font_size * 0.8);
                (title_w.max(sub_w) + 18.0).max(44.0)
            };
            let buttons_w: f32 = modal
                .items
                .iter()
                .enumerate()
                .map(|(index, i)| button_width(index, &i.title) + 8.0)
                .sum();
            let btn_h = if extras.sublabels.is_empty() {
                btn_h
            } else {
                btn_h + line_h
            };
            let checkbox_h = if extras.checkbox.is_some() {
                line_h + 8.0
            } else {
                0.0
            };
            let modal_w = (440.0f32)
                .max(buttons_w + pad * 2.0)
                .min((bounds.width() - 24.0).max(bounds.width().min(160.0)));
            let has_detail = modal.detail.as_deref().is_some_and(|d| !d.is_empty());
            let text_w = (modal_w - pad * 2.0 - 26.0).max(0.0);
            let wrap = |text: &str, size: f32| {
                wrap_lines(&truncate_utf8_chars(text, 2000), text_w, font, size)
            };
            let message = wrap(&modal.message, font.font_size);
            let detail = modal
                .detail
                .as_deref()
                .map(|d| wrap(d, font.font_size * 0.9));
            let height_of = |text: &str| text.split('\n').count() as f32 * line_h;
            let message_h = height_of(&message);
            let detail_h = detail.as_deref().map_or(line_h, height_of);
            let raw_modal_h = pad
                + message_h
                + if has_detail { detail_h + 8.0 } else { 0.0 }
                + checkbox_h
                + 14.0
                + btn_h
                + pad;
            let modal_h = raw_modal_h.min((bounds.height() - 16.0).max(bounds.height().min(90.0)));
            let modal_x = bounds.min_x() + ((bounds.width() - modal_w) * 0.5).max(0.0);
            let modal_y = bounds.min_y() + ((bounds.height() - modal_h) * 0.5).max(0.0);
            let card_rect = Rect::from_xywh(modal_x, modal_y, modal_w, modal_h).clamp_to_bounds(bounds);

            let dismiss_size = 20.0f32.min(card_rect.width()).min(card_rect.height());
            let mut dismiss_rect = Rect::from_xywh(
                (card_rect.max_x() - dismiss_size - 6.0).max(card_rect.min_x()),
                card_rect.min_y() + 6.0f32.min(card_rect.height() * 0.2),
                dismiss_size,
                dismiss_size,
            )
            .clamp_to_bounds(card_rect);

            let msg_x = (card_rect.min_x() + pad).min(dismiss_rect.min_x());
            let msg_w = (dismiss_rect.min_x() - msg_x - 6.0).max(0.0);
            let msg_rect = Rect::from_xywh(
                msg_x,
                card_rect.min_y() + pad.min(card_rect.height() * 0.2),
                msg_w,
                message_h.min(card_rect.height()),
            )
            .clamp_to_bounds(card_rect);

            let detail_rect = if has_detail {
                let dy = (msg_rect.max_y() + 6.0).min(card_rect.max_y());
                Some(
                    Rect::from_xywh(
                        msg_x,
                        dy,
                        (card_rect.max_x() - msg_x - pad).max(0.0),
                        detail_h.min((card_rect.max_y() - dy).max(0.0)),
                    )
                    .clamp_to_bounds(card_rect),
                )
            } else {
                None
            };

            let mut action_buttons = Vec::new();
            let btn_y = (card_rect.max_y() - pad.min(8.0) - btn_h)
                .max(detail_rect.map_or(msg_rect.max_y(), |r| r.max_y()) + 4.0);
            let actual_btn_h = btn_h.min((card_rect.max_y() - btn_y).max(0.0));
            if actual_btn_h > 0.0 {
                let mut cur_bx = card_rect.min_x() + pad;
                for (index, item) in modal.items.iter().enumerate() {
                    let bw = button_width(index, &item.title)
                        .min((card_rect.max_x() - cur_bx - 4.0).max(0.0));
                    if bw <= 4.0 {
                        break;
                    }
                    let br = Rect::from_xywh(cur_bx, btn_y, bw, actual_btn_h)
                        .clamp_to_bounds(card_rect);
                    action_buttons.push((item.title.clone(), br));
                    cur_bx = br.max_x() + 8.0;
                }
            }

            // No close button; the text above was still laid out around its place.
            if modal.id == TRUST_PROMPT_ID {
                dismiss_rect = Rect::zero();
            }

            let checkbox = extras.checkbox.clone().map(|(label, checked)| {
                let row = Rect::from_xywh(
                    msg_x,
                    btn_y - checkbox_h,
                    (card_rect.max_x() - msg_x - pad).max(0.0),
                    line_h,
                )
                .clamp_to_bounds(card_rect);
                (row, label, checked)
            });

            layouts.push(NotificationCardLayout {
                sublabels: extras.sublabels.clone(),
                checkbox,
                id: modal.id.clone(),
                severity: modal.severity,
                message,
                detail,
                source: None,
                progress: None,
                expanded: true,
                modal: true,
                card_rect,
                message_rect: msg_rect,
                detail_rect,
                progress_rect: None,
                source_rect: None,
                expand_rect: None,
                dismiss_rect,
                action_buttons,
            });
        }

        layouts
    }

    fn compute_center_bounds(bounds: Rect) -> Rect {
        let margin_r = 10.0f32.min(bounds.width() * 0.05);
        let margin_b = if bounds.height() > 80.0 { 28.0 } else { 4.0 };
        let w = 420.0f32
            .min((bounds.width() - margin_r * 2.0).max(0.0))
            .max(bounds.width().min(180.0));
        let h = 380.0f32
            .min((bounds.height() - margin_b - 12.0).max(0.0))
            .max(bounds.height().min(100.0));
        let x = (bounds.max_x() - w - margin_r).max(bounds.min_x());
        let y = (bounds.max_y() - h - margin_b).max(bounds.min_y());
        Rect::from_xywh(x, y, w, h).clamp_to_bounds(bounds)
    }

    fn render_notification_center(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let mut hits: Vec<(Rect, NotificationHitTarget)> = Vec::new();
        if !*self.center_open.read() {
            *self.center_hits.write() = hits;
            return;
        }
        let drawer = Self::compute_center_bounds(bounds);
        if !drawer.is_finite_positive() {
            *self.center_hits.write() = hits;
            return;
        }

        scene.push_shadow(Shadow {
            bounds: drawer,
            offset: Point::new(0.0, 4.0),
            blur: 16.0,
            spread: 0.0,
            color: theme.widgets.widget_shadow,
        });
        scene.push_finite_quad(
            Quad::new(drawer)
                .with_background(theme.widgets.notification_bg)
                .with_border(theme.widgets.notification_border, 1.0)
                .with_corner_radius(6.0),
        );

        let header_h = 30.0f32.min(drawer.height());
        let header_rect = Rect::from_xywh(drawer.min_x(), drawer.min_y(), drawer.width(), header_h);
        scene.push_finite_quad(
            Quad::new(header_rect)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let entries = self.history.read().clone();
        let dnd = *self.do_not_disturb.read();
        let title = if entries.is_empty() {
            "NO NEW NOTIFICATIONS".to_string()
        } else {
            format!("NOTIFICATIONS ({})", entries.len())
        };
        let btn_size = 22.0f32.min(header_h - 4.0).max(14.0);
        let btn_y = header_rect.min_y() + ((header_h - btn_size) * 0.5).max(0.0);
        let close_r = Rect::from_xywh(
            (header_rect.max_x() - btn_size - 6.0).max(header_rect.min_x()),
            btn_y,
            btn_size,
            btn_size,
        );
        let clear_r = Rect::from_xywh(
            (close_r.min_x() - btn_size - 4.0).max(header_rect.min_x()),
            btn_y,
            btn_size,
            btn_size,
        );
        let dnd_r = Rect::from_xywh(
            (clear_r.min_x() - btn_size - 4.0).max(header_rect.min_x()),
            btn_y,
            btn_size,
            btn_size,
        );

        let title_w = (dnd_r.min_x() - header_rect.min_x() - 14.0).max(0.0);
        if title_w > 8.0 {
            scene.push_finite_text(
                GlyphRun::new(
                    title,
                    Point::new(
                        header_rect.min_x() + 10.0,
                        header_rect.min_y() + ((header_h - font.line_height) * 0.5).max(0.0),
                    ),
                    Rect::from_xywh(header_rect.min_x() + 10.0, header_rect.min_y(), title_w, header_h),
                    theme.sidebar_header_fg,
                    font.font_size * 0.82,
                )
                .with_font_metrics(font),
            );
        }

        if dnd {
            scene.push_finite_quad(
                Quad::new(dnd_r)
                    .with_background(theme.chrome.option_active_bg)
                    .with_border(theme.chrome.option_active_border, 1.0)
                    .with_corner_radius(3.0),
            );
        }
        let dnd_icon = if dnd { "$(bell-slash)" } else { "$(bell)" };
        let _ = push_label_glyph_runs(
            scene,
            dnd_icon,
            Point::new(dnd_r.min_x() + 3.0, dnd_r.min_y() + 2.0),
            dnd_r,
            font,
            font.font_size * 0.9,
            if dnd {
                theme.chrome.option_active_fg
            } else {
                theme.widgets.notification_fg
            },
            false,
            false,
            false,
        );
        let _ = push_label_glyph_runs(
            scene,
            "$(clear-all)",
            Point::new(clear_r.min_x() + 3.0, clear_r.min_y() + 2.0),
            clear_r,
            font,
            font.font_size * 0.9,
            theme.widgets.notification_fg,
            false,
            false,
            false,
        );
        let _ = push_label_glyph_runs(
            scene,
            "$(chevron-down)",
            Point::new(close_r.min_x() + 3.0, close_r.min_y() + 2.0),
            close_r,
            font,
            font.font_size * 0.9,
            theme.widgets.notification_fg,
            false,
            false,
            false,
        );
        hits.push((dnd_r, NotificationHitTarget::CenterToggleDnd));
        hits.push((clear_r, NotificationHitTarget::CenterClearAll));
        hits.push((close_r, NotificationHitTarget::CenterClose));

        let body_rect = Rect::from_xywh(
            drawer.min_x(),
            header_rect.max_y(),
            drawer.width(),
            (drawer.max_y() - header_rect.max_y()).max(0.0),
        );
        if !body_rect.is_finite_positive() {
            *self.center_hits.write() = hits;
            return;
        }

        scene.push_clip(body_rect);
        let line_h = font.line_height.max(12.0);
        let pad = 10.0;
        let btn_h = 22.0;

        if entries.is_empty() {
            let empty_msg = if dnd {
                "Do Not Disturb is enabled — no notifications recorded."
            } else {
                "No notifications."
            };
            scene.push_finite_text(
                GlyphRun::new(
                    empty_msg.to_string(),
                    Point::new(body_rect.min_x() + pad, body_rect.min_y() + pad),
                    body_rect,
                    theme.tab_inactive_fg,
                    font.font_size * 0.9,
                )
                .with_font_metrics(font),
            );
            scene.pop_clip();
            *self.center_hits.write() = hits;
            return;
        }

        let prepared: Vec<_> =
            entries
                .iter()
                .rev()
                .map(|e| {
                    let has_detail = e.notification.detail.as_deref().is_some_and(|d| !d.is_empty());
                    let dis_min_x = (body_rect.max_x() - 24.0).max(body_rect.min_x());
                    let mut right_hdr = dis_min_x - 2.0;
                    if has_detail {
                        right_hdr = (right_hdr - 18.0).max(body_rect.min_x()) - 4.0;
                    }
                    let msg_x = body_rect.min_x() + pad;
                    let msg_w = (right_hdr - msg_x - 4.0).max(0.0);
                    let detail_w = (body_rect.max_x() - msg_x - pad).max(0.0);
                    let wrapped_msg = wrap_lines(
                        &truncate_utf8_chars(&e.notification.message, 200),
                        msg_w,
                        font,
                        font.font_size,
                    );
                    let wrapped_detail = (has_detail && e.meta.expanded)
                        .then(|| {
                            e.notification.detail.as_deref().map(|d| {
                                wrap_lines(
                                    &truncate_utf8_chars(d, 400),
                                    detail_w,
                                    font,
                                    font.font_size * 0.88,
                                )
                            })
                        })
                        .flatten();
                    let msg_h = wrapped_msg.split('\n').count().max(1) as f32 * line_h;
                    let detail_text_h = wrapped_detail
                        .as_deref()
                        .map_or(0.0, |d| d.split('\n').count().max(1) as f32 * line_h);
                    let detail_h = if detail_text_h > 0.0 {
                        detail_text_h + 4.0
                    } else {
                        0.0
                    };
                    let prog_h = if e.meta.progress.is_some() { 8.0 } else { 0.0 };
                    let has_footer = !e.notification.items.is_empty()
                        || e.meta.source.as_deref().is_some_and(|s| !s.is_empty());
                    let footer_h = if has_footer { 6.0 + btn_h } else { 0.0 };
                    let total_card_h = pad + msg_h + detail_h + prog_h + footer_h + pad;
                    (e, wrapped_msg, wrapped_detail, msg_h, detail_text_h, total_card_h)
                })
                .collect();

        let total_h: f32 = prepared.iter().map(|(_, _, _, _, _, ch)| ch + 1.0).sum();
        let max_scroll = (total_h - body_rect.height()).max(0.0);
        let scroll = (*self.center_scroll_top.read()).clamp(0.0, max_scroll);
        let pulse_phase = *self.pulse_phase.read();

        let mut cur_y = body_rect.min_y() - scroll;
        for (entry, wrapped_msg, wrapped_detail, msg_h, detail_text_h, ch) in prepared {
            let card_rect = Rect::from_xywh(body_rect.min_x(), cur_y, body_rect.width(), ch);
            cur_y += ch + 1.0;
            if card_rect.max_y() <= body_rect.min_y() {
                continue;
            }
            if card_rect.min_y() >= body_rect.max_y() {
                break;
            }

            let notif = &entry.notification;
            let meta = &entry.meta;
            let accent = match notif.severity {
                NotificationSeverity::Info => theme.editor_info_foreground,
                NotificationSeverity::Warning => theme.editor_warning_foreground,
                NotificationSeverity::Error => theme.editor_error_foreground,
            };
            scene.push_finite_quad(
                Quad::new(card_rect)
                    .with_background(theme.widgets.notification_bg)
                    .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
            );
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(card_rect.min_x(), card_rect.min_y(), 3.0, card_rect.height()))
                    .with_background(accent),
            );

            let dis_r = Rect::from_xywh(
                (card_rect.max_x() - 24.0).max(card_rect.min_x()),
                card_rect.min_y() + 6.0,
                18.0,
                18.0,
            );
            scene.push_finite_text(
                GlyphRun::new(
                    "✕".to_string(),
                    Point::new(dis_r.min_x() + 3.0, dis_r.min_y() + 1.0),
                    dis_r,
                    theme.tab_inactive_fg,
                    font.font_size * 0.85,
                )
                .with_font_metrics(font),
            );
            if let Some(clipped) = dis_r.intersect(&body_rect) {
                hits.push((clipped, NotificationHitTarget::Dismiss { id: notif.id.clone() }));
            }

            let has_detail = notif.detail.as_deref().is_some_and(|d| !d.is_empty());
            let mut right_hdr = dis_r.min_x() - 2.0;
            if has_detail {
                let exp_r = Rect::from_xywh((right_hdr - 18.0).max(card_rect.min_x()), card_rect.min_y() + 6.0, 18.0, 18.0);
                let _ = push_label_glyph_runs(
                    scene,
                    if meta.expanded { "$(chevron-up)" } else { "$(chevron-down)" },
                    Point::new(exp_r.min_x() + 2.0, exp_r.min_y() + 1.0),
                    exp_r,
                    font,
                    font.font_size * 0.85,
                    theme.tab_inactive_fg,
                    false,
                    false,
                    false,
                );
                if let Some(clipped) = exp_r.intersect(&body_rect) {
                    hits.push((
                        clipped,
                        NotificationHitTarget::ToggleExpand {
                            id: notif.id.clone(),
                        },
                    ));
                }
                right_hdr = exp_r.min_x() - 4.0;
            }

            let msg_x = card_rect.min_x() + pad;
            let msg_w = (right_hdr - msg_x - 4.0).max(0.0);
            let msg_r = Rect::from_xywh(msg_x, card_rect.min_y() + pad, msg_w, msg_h);
            push_wrapped_label_lines(
                scene,
                &wrapped_msg,
                msg_r,
                font,
                font.font_size,
                line_h,
                theme.widgets.notification_fg,
            );

            let mut iy = msg_r.max_y();
            if let Some(detail) = wrapped_detail.as_deref() {
                let dr = Rect::from_xywh(
                    msg_x,
                    iy + 2.0,
                    (card_rect.max_x() - msg_x - pad).max(0.0),
                    detail_text_h,
                );
                push_wrapped_label_lines(
                    scene,
                    detail,
                    dr,
                    font,
                    font.font_size * 0.88,
                    line_h,
                    theme.tab_inactive_fg,
                );
                iy = dr.max_y() + 2.0;
            }

            if let Some(prog) = meta.progress {
                let pr = Rect::from_xywh(
                    msg_x,
                    iy + 3.0,
                    (card_rect.max_x() - msg_x - pad).max(0.0),
                    4.0,
                );
                draw_progress_bar(scene, pr, prog, pulse_phase, theme);
                iy = pr.max_y() + 2.0;
            }

            let footer_y = (card_rect.max_y() - pad - btn_h).max(iy + 2.0);
            let mut bx = msg_x;
            for item in &notif.items {
                let bw = (measure_label_width(&item.title, font, font.font_size * 0.88) + 14.0)
                    .max(36.0)
                    .min((card_rect.max_x() - bx - pad).max(0.0));
                if bw <= 4.0 {
                    break;
                }
                let br = Rect::from_xywh(bx, footer_y, bw, btn_h);
                scene.push_finite_quad(
                    Quad::new(br)
                        .with_background(theme.widgets.button_bg)
                        .with_border(theme.chrome.button_border, 1.0)
                        .with_corner_radius(3.0),
                );
                scene.push_clip(br);
                let _ = push_label_glyph_runs(
                    scene,
                    &item.title,
                    Point::new(br.min_x() + 6.0, br.min_y() + ((btn_h - font.line_height) * 0.5).max(0.0)),
                    br,
                    font,
                    font.font_size * 0.88,
                    theme.chrome.button_fg,
                    false,
                    false,
                    false,
                );
                scene.pop_clip();
                if let Some(clipped) = br.intersect(&body_rect) {
                    hits.push((
                        clipped,
                        NotificationHitTarget::Action {
                            id: notif.id.clone(),
                            title: item.title.clone(),
                        },
                    ));
                }
                bx = br.max_x() + 6.0;
            }
            if let Some(src) = meta.source.as_deref().filter(|s| !s.is_empty()) {
                let src_label = format!("Source: {src}");
                let avail = (card_rect.max_x() - bx - pad).max(0.0);
                if avail > 16.0 {
                    scene.push_finite_text(
                        GlyphRun::new(
                            font.truncate_text_to_width(&src_label, avail, font.font_size * 0.82),
                            Point::new(bx, footer_y + ((btn_h - font.line_height) * 0.5).max(0.0)),
                            Rect::from_xywh(bx, footer_y, avail, btn_h),
                            theme.chrome.description_fg,
                            font.font_size * 0.82,
                        )
                        .with_font_metrics(font),
                    );
                }
            }
        }

        theme.push_scrollbar(scene, body_rect, total_h, scroll);
        scene.pop_clip();
        *self.center_hits.write() = hits;
    }

    fn hit_test_target(&self, pos: Point, bounds: Rect) -> Option<NotificationHitTarget> {
        let font = self.last_font.read().clone();
        let layouts = self.compute_layouts(bounds, &font);
        let has_modal = layouts.iter().any(|l| l.modal);

        for card in layouts.iter().rev() {
            if has_modal && !card.modal {
                continue;
            }
            for (title, rect) in &card.action_buttons {
                if rect.contains(pos) {
                    return Some(NotificationHitTarget::Action {
                        id: card.id.clone(),
                        title: title.clone(),
                    });
                }
            }
            if card.checkbox.as_ref().is_some_and(|(row, ..)| row.contains(pos)) {
                return Some(NotificationHitTarget::Checkbox {
                    id: card.id.clone(),
                });
            }
            if card.expand_rect.is_some_and(|r| r.contains(pos)) {
                return Some(NotificationHitTarget::ToggleExpand {
                    id: card.id.clone(),
                });
            }
            if card.dismiss_rect.width() > 0.0 && card.dismiss_rect.contains(pos) {
                return Some(NotificationHitTarget::Dismiss {
                    id: card.id.clone(),
                });
            }
        }
        if has_modal {
            return Some(NotificationHitTarget::Backdrop);
        }
        if *self.center_open.read() {
            for (rect, target) in self.center_hits.read().iter() {
                if rect.contains(pos) {
                    return Some(target.clone());
                }
            }
        }
        None
    }

    pub fn accessibility_nodes(&self, bounds: Rect, font: &FontMetrics) -> Vec<AccessibleNode> {
        let layouts = self.compute_layouts(bounds, font);
        let mut nodes = Vec::new();
        for card in layouts {
            let sev_label = match card.severity {
                NotificationSeverity::Info => "Information",
                NotificationSeverity::Warning => "Warning",
                NotificationSeverity::Error => "Error",
            };
            let (node_id, role) = if card.modal {
                (
                    format!("notifications.modal.{}", card.id),
                    AccessibleRole::Dialog,
                )
            } else {
                (
                    format!("notifications.toast.{}", card.id),
                    AccessibleRole::Panel,
                )
            };

            let mut container =
                AccessibleNode::new(node_id.clone(), role, card.message.clone(), card.card_rect)
                    .with_description(sev_label)
                    .with_live(AccessibleLive::Polite);

            if let Some(detail) = &card.detail {
                if let Some(d_rect) = card.detail_rect {
                    container.add_child(AccessibleNode::new(
                        format!("{}.detail", node_id),
                        AccessibleRole::StaticText,
                        detail.clone(),
                        d_rect,
                    ));
                }
            }

            for (idx, (title, rect)) in card.action_buttons.iter().enumerate() {
                container.add_child(
                    AccessibleNode::new(
                        format!("{}.action.{}", node_id, idx),
                        AccessibleRole::Button,
                        title.clone(),
                        *rect,
                    )
                    .with_action("press"),
                );
            }

            if card.dismiss_rect.width() > 0.0 {
                container.add_child(
                    AccessibleNode::new(
                        format!("{}.dismiss", node_id),
                        AccessibleRole::Button,
                        "Close Notification",
                        card.dismiss_rect,
                    )
                    .with_action("press"),
                );
            }

            nodes.push(container);
        }
        nodes
    }
}

fn draw_progress_bar(
    scene: &mut Scene,
    track: Rect,
    progress: NotificationProgress,
    pulse_phase: f32,
    theme: &WorkbenchThemeStyles,
) {
    if !track.is_finite_positive() {
        return;
    }
    scene.push_finite_quad(
        Quad::new(track)
            .with_background(theme.panel_border)
            .with_corner_radius(2.0),
    );
    match progress {
        NotificationProgress::Determinate(ratio) => {
            let clamped = ratio.clamp(0.0, 1.0);
            if clamped > 0.0 {
                let fill = Rect::from_xywh(
                    track.min_x(),
                    track.min_y(),
                    (track.width() * clamped).max(2.0).min(track.width()),
                    track.height(),
                );
                scene.push_finite_quad(
                    Quad::new(fill)
                        .with_background(theme.activity_bar_active_border)
                        .with_corner_radius(2.0),
                );
            }
        }
        NotificationProgress::Indeterminate => {
            let seg_w = (track.width() * 0.28).max(12.0).min(track.width());
            let travel = (track.width() - seg_w).max(0.0);
            let offset = travel * pulse_phase.clamp(0.0, 1.0);
            let seg = Rect::from_xywh(track.min_x() + offset, track.min_y(), seg_w, track.height());
            scene.push_finite_quad(
                Quad::new(seg)
                    .with_background(theme.activity_bar_active_border)
                    .with_corner_radius(2.0),
            );
        }
    }
}

impl View for NotificationsOverlay {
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
        *self.last_font.write() = font.clone();
        self.render_notification_center(bounds, theme, font, scene);
        let layouts = self.compute_layouts(bounds, font);
        if layouts.is_empty() {
            return;
        }
        let pulse_phase = *self.pulse_phase.read();

        if layouts.iter().any(|l| l.modal) {
            scene.push_finite_quad(
                Quad::new(bounds).with_background(Rgba::new(0.0, 0.0, 0.0, 0.45)),
            );
        }

        for card in layouts {
            let accent = match card.severity {
                NotificationSeverity::Info => theme.editor_info_foreground,
                NotificationSeverity::Warning => theme.editor_warning_foreground,
                NotificationSeverity::Error => theme.editor_error_foreground,
            };

            scene.push_shadow(Shadow {
                bounds: card.card_rect,
                offset: Point::new(0.0, 4.0),
                blur: 12.0,
                spread: 0.0,
                color: theme.widgets.widget_shadow,
            });

            // Dialogs use the editor widget colours, toasts the notification colours.
            let (card_bg, card_border, card_radius) = if card.modal {
                (theme.widgets.widget_bg, theme.widgets.widget_border, 8.0)
            } else {
                (
                    theme.widgets.notification_bg,
                    theme.widgets.notification_border,
                    4.0,
                )
            };
            scene.push_finite_quad(
                Quad::new(card.card_rect)
                    .with_background(card_bg)
                    .with_border(card_border, 1.0)
                    .with_corner_radius(card_radius),
            );

            // Severity left accent stripe
            let stripe_rect = Rect::from_xywh(
                card.card_rect.min_x(),
                card.card_rect.min_y(),
                3.0f32.min(card.card_rect.width()),
                card.card_rect.height(),
            )
            .clamp_to_bounds(card.card_rect);
            scene.push_finite_quad(Quad::new(stripe_rect).with_background(accent));

            if card.modal {
                let line_h = font.line_height.max(12.0);
                let texts = [
                    (
                        Some(card.message.as_str()),
                        Some(card.message_rect),
                        font.font_size,
                        theme.widgets.notification_fg,
                    ),
                    (
                        card.detail.as_deref(),
                        card.detail_rect,
                        font.font_size * 0.9,
                        theme.tab_inactive_fg,
                    ),
                ];
                for (text, rect, size, color) in texts {
                    let (Some(text), Some(rect)) = (text, rect) else {
                        continue;
                    };
                    scene.push_clip(rect);
                    for (index, line) in text.split('\n').enumerate() {
                        let origin =
                            Point::new(rect.min_x(), rect.min_y() + index as f32 * line_h);
                        scene.push_finite_text(
                            GlyphRun::new(line.to_string(), origin, rect, color, size)
                                .with_font_metrics(font),
                        );
                    }
                    scene.pop_clip();
                }
            }

            // Message
            if !card.modal && card.message_rect.width() > 0.0 && card.message_rect.height() > 0.0 {
                let line_h = font.line_height.max(12.0);
                push_wrapped_label_lines(
                    scene,
                    &card.message,
                    card.message_rect,
                    font,
                    font.font_size,
                    line_h,
                    theme.widgets.notification_fg,
                );
            }

            // Non-modal expanded detail
            if let (Some(detail), Some(d_rect), false) =
                (&card.detail, card.detail_rect, card.modal)
            {
                if d_rect.width() > 0.0 && d_rect.height() > 0.0 {
                    let line_h = font.line_height.max(12.0);
                    push_wrapped_label_lines(
                        scene,
                        detail,
                        d_rect,
                        font,
                        font.font_size * 0.9,
                        line_h,
                        theme.tab_inactive_fg,
                    );
                }
            }

            // Live progress bar (0.0..=1.0 determinate or indeterminate pulse)
            if let (Some(prog), Some(p_rect)) = (card.progress, card.progress_rect) {
                draw_progress_bar(scene, p_rect, prog, pulse_phase, theme);
            }

            // Source attribution label (e.g. "Source: rust-analyzer")
            if let (Some(src), Some(s_rect)) = (card.source.as_deref(), card.source_rect) {
                if !src.is_empty() && s_rect.width() > 4.0 && s_rect.height() > 0.0 {
                    let label = format!("Source: {src}");
                    scene.push_finite_text(
                        GlyphRun::new(
                            font.truncate_text_to_width(&label, s_rect.width(), font.font_size * 0.82),
                            s_rect.origin,
                            s_rect,
                            theme.chrome.description_fg,
                            font.font_size * 0.82,
                        )
                        .with_font_metrics(font),
                    );
                }
            }

            // Expand/collapse detail chevron
            if let Some(exp_r) = card.expand_rect {
                if exp_r.width() > 0.0 && exp_r.height() > 0.0 {
                    let _ = push_label_glyph_runs(
                        scene,
                        if card.expanded { "$(chevron-up)" } else { "$(chevron-down)" },
                        Point::new(exp_r.min_x() + 2.0, exp_r.min_y() + 2.0),
                        exp_r,
                        font,
                        font.font_size * 0.88,
                        theme.tab_inactive_fg,
                        false,
                        false,
                        false,
                    );
                }
            }

            // Dismiss [✕] button
            if card.dismiss_rect.width() > 0.0 && card.dismiss_rect.height() > 0.0 {
                let tx = (card.dismiss_rect.min_x() + 4.0).min(card.dismiss_rect.max_x());
                let ty = (card.dismiss_rect.min_y() + 2.0).min(card.dismiss_rect.max_y());
                scene.push_finite_text(
                    GlyphRun::new(
                        "✕".to_string(),
                        Point::new(tx, ty),
                        card.dismiss_rect,
                        theme.tab_inactive_fg,
                        font.font_size * 0.9,
                    )
                    .with_font_metrics(font),
                );
            }

            if let Some((row, label, checked)) = &card.checkbox {
                let focused = self.focused_button(&card.id) == card.action_buttons.len();
                let side = 12.0f32.min(row.height());
                let square = Rect::from_xywh(
                    row.min_x(),
                    row.min_y() + (row.height() - side) * 0.5,
                    side,
                    side,
                );
                let border = if focused {
                    theme.activity_bar_active_border
                } else {
                    theme.widgets.widget_border
                };
                scene.push_finite_quad(Quad::new(square).with_border(border, 1.0));
                if *checked {
                    let _ = push_label_glyph_runs(
                        scene,
                        "$(check)",
                        Point::new(square.min_x(), square.min_y() - 2.0),
                        *row,
                        font,
                        side,
                        theme.widgets.notification_fg,
                        false,
                        false,
                        false,
                    );
                }
                scene.push_finite_text(
                    GlyphRun::new(
                        label.clone(),
                        Point::new(square.max_x() + 6.0, row.min_y()),
                        *row,
                        theme.widgets.notification_fg,
                        font.font_size * 0.9,
                    )
                    .with_font_metrics(font),
                );
            }

            // Action buttons
            let focused = card.modal.then(|| self.focused_button(&card.id));
            for (index, (title, btn_rect)) in card.action_buttons.iter().enumerate() {
                if btn_rect.width() <= 0.0 || btn_rect.height() <= 0.0 {
                    continue;
                }
                let (border, border_w) = if focused == Some(index) {
                    (theme.activity_bar_active_border, 2.0)
                } else {
                    (theme.chrome.button_border, 1.0)
                };
                scene.push_finite_quad(
                    Quad::new(*btn_rect)
                        .with_background(theme.widgets.button_bg)
                        .with_border(border, border_w)
                        .with_corner_radius(3.0),
                );
                let sublabel = card.sublabels.get(index);
                let lines = if sublabel.is_some() { 2.0 } else { 1.0 };
                let tx = (btn_rect.min_x() + 7.0).min(btn_rect.max_x());
                let ty = btn_rect.min_y()
                    + ((btn_rect.height() - font.line_height * lines) * 0.5).max(0.0);
                if let Some(sublabel) = sublabel {
                    let origin = Point::new(tx, ty + font.line_height);
                    scene.push_finite_text(
                        GlyphRun::new(
                            sublabel.clone(),
                            origin,
                            *btn_rect,
                            theme.chrome.button_fg,
                            font.font_size * 0.8,
                        )
                        .with_font_metrics(font),
                    );
                }
                let text_rect = Rect::from_xywh(
                    tx,
                    ty,
                    (btn_rect.max_x() - tx).max(0.0),
                    font.line_height.min(btn_rect.height()),
                )
                .clamp_to_bounds(*btn_rect);
                scene.push_clip(*btn_rect);
                let _ = push_label_glyph_runs(
                    scene,
                    title,
                    Point::new(tx, ty),
                    text_rect,
                    font,
                    font.font_size * 0.9,
                    theme.chrome.button_fg,
                    false,
                    false,
                    false,
                );
                scene.pop_clip();
            }
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseDown(mouse) => {
                let Some(target) = self.hit_test_target(mouse.position, bounds) else {
                    return EventResult::Ignored;
                };
                match target {
                    NotificationHitTarget::Action { id, title } => {
                        self.remove_local(&id);
                        self.last_action = Some(NotificationUiAction::SelectAction {
                            id,
                            action_title: title,
                        });
                        EventResult::Consumed
                    }
                    NotificationHitTarget::Dismiss { id } => {
                        self.remove_local(&id);
                        self.last_action = Some(NotificationUiAction::Dismiss { id });
                        EventResult::Consumed
                    }
                    NotificationHitTarget::ToggleExpand { id } => {
                        self.toggle_expanded(&id);
                        EventResult::Consumed
                    }
                    NotificationHitTarget::CenterToggleDnd => {
                        self.toggle_do_not_disturb();
                        EventResult::Consumed
                    }
                    NotificationHitTarget::CenterClearAll => {
                        self.clear_all();
                        EventResult::Consumed
                    }
                    NotificationHitTarget::CenterClose => {
                        self.close_center();
                        EventResult::Consumed
                    }
                    NotificationHitTarget::Checkbox { id } => {
                        self.toggle_checkbox(&id);
                        EventResult::Consumed
                    }
                    NotificationHitTarget::Backdrop => EventResult::Consumed,
                }
            }
            InputEvent::ScrollWheel(scroll)
                if *self.center_open.read()
                    && Self::compute_center_bounds(bounds).contains(scroll.position)
                    && scroll.delta_y.is_finite() =>
            {
                let mut scroll_top = self.center_scroll_top.write();
                *scroll_top = (*scroll_top - scroll.delta_y).max(0.0);
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                if self.has_modal() {
                    if key.key == KeyCode::Escape {
                        let modal_id = self
                            .notifications
                            .read()
                            .iter()
                            .rev()
                            .find(|n| n.modal)
                            .map(|n| n.id.clone());
                        if let Some(id) = modal_id.filter(|id| id != TRUST_PROMPT_ID) {
                            self.remove_local(&id);
                            self.last_action = Some(NotificationUiAction::Dismiss { id });
                        }
                    } else {
                        self.handle_dialog_key(key);
                    }
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            _ => {
                if self.has_modal() {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PromptUiAction {
    SubmitQuickPick {
        id: String,
        value: Value,
    },
    SelectQuickPickItem {
        id: String,
        client_id: Option<String>,
        item: Value,
    },
    SubmitInputBox {
        id: String,
        value: String,
    },
    ValidateInput {
        id: String,
        client_id: Option<String>,
        value: String,
    },
    QuickInputValueChanged {
        id: String,
        value: String,
    },
    Cancel {
        id: String,
    },
}

#[derive(Debug, Clone)]
pub enum ActivePromptKind {
    QuickPick {
        items: Vec<Value>,
        filtered_indices: Vec<usize>,
        selected_index: usize,
        picked_indices: HashSet<usize>,
        can_pick_many: bool,
        filter_query: String,
        place_holder: Option<String>,
        title: Option<String>,
        has_on_did_select_item: bool,
    },
    InputBox {
        prompt: Option<String>,
        place_holder: Option<String>,
        input_text: String,
        password: bool,
        title: Option<String>,
        has_validate_input: bool,
        validation_message: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct ActivePromptUi {
    pub id: String,
    pub client_id: Option<String>,
    pub kind: ActivePromptKind,
}

impl ActivePromptUi {
    fn from_ext(ext: &ExtPromptState) -> Self {
        let kind = match &ext.kind {
            ExtPromptKind::QuickPick {
                items,
                can_pick_many,
                place_holder,
                title,
                has_on_did_select_item,
                ..
            } => {
                let filtered_indices = (0..items.len()).collect();
                let first_sel = items
                    .iter()
                    .position(|it| !quick_pick_item_is_separator(it))
                    .unwrap_or(0);
                ActivePromptKind::QuickPick {
                    items: items.clone(),
                    filtered_indices,
                    selected_index: first_sel,
                    picked_indices: HashSet::new(),
                    can_pick_many: *can_pick_many,
                    filter_query: String::new(),
                    place_holder: place_holder.clone(),
                    title: title.clone(),
                    has_on_did_select_item: *has_on_did_select_item,
                }
            }
            ExtPromptKind::InputBox {
                prompt,
                place_holder,
                value,
                password,
                title,
                has_validate_input,
                ..
            } => ActivePromptKind::InputBox {
                prompt: prompt.clone(),
                place_holder: place_holder.clone(),
                input_text: value.clone().unwrap_or_default(),
                password: *password,
                title: title.clone(),
                has_validate_input: *has_validate_input,
                validation_message: None,
            },
        };
        Self {
            id: ext.id.clone(),
            client_id: ext.client_id.clone(),
            kind,
        }
    }

    pub fn set_validation_message(&mut self, msg: Option<String>) {
        if let ActivePromptKind::InputBox {
            validation_message, ..
        } = &mut self.kind
        {
            *validation_message = msg;
        }
    }
}

fn quick_pick_item_label(item: &Value) -> String {
    item.get("label")
        .and_then(|v| v.as_str())
        .or_else(|| item.as_str())
        .unwrap_or("")
        .to_string()
}

fn quick_pick_item_description(item: &Value) -> Option<String> {
    item.get("description")
        .or_else(|| item.get("detail"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn quick_pick_item_is_separator(item: &Value) -> bool {
    item.get("kind").and_then(Value::as_i64) == Some(-1)
        || item
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("separator"))
}

fn refilter_quick_pick(
    items: &[Value],
    query: &str,
    filtered_indices: &mut Vec<usize>,
    selected_index: &mut usize,
) -> Vec<Vec<usize>> {
    let trimmed = query.trim();
    filtered_indices.clear();
    let mut match_indices_out: Vec<Vec<usize>> = Vec::new();

    if trimmed.is_empty() {
        for idx in 0..items.len() {
            filtered_indices.push(idx);
            match_indices_out.push(Vec::new());
        }
    } else {
        let mut matcher = NucleoMatcher::new(Config::DEFAULT);
        let pattern = parse_nucleo_pattern(trimmed);
        let mut char_buf = Vec::new();
        let mut label_idx = Vec::new();
        let mut desc_idx = Vec::new();
        let mut scored: Vec<(u32, usize, Vec<usize>)> = Vec::new();

        for (idx, item) in items.iter().enumerate() {
            if quick_pick_item_is_separator(item) {
                continue;
            }
            let label = quick_pick_item_label(item);
            let label_score = score_nucleo_match(
                &pattern,
                trimmed,
                &label,
                &mut matcher,
                &mut char_buf,
                &mut label_idx,
            );
            let label_hits: Vec<usize> = label_idx.iter().map(|&i| i as usize).collect();

            let desc_score = quick_pick_item_description(item).and_then(|desc| {
                let full = format!("{label}  —  {desc}");
                score_nucleo_match(
                    &pattern,
                    trimmed,
                    &full,
                    &mut matcher,
                    &mut char_buf,
                    &mut desc_idx,
                )
            });
            let full_hits: Vec<usize> = desc_idx.iter().map(|&i| i as usize).collect();

            let (combined, chosen_hits) = match (label_score, desc_score) {
                (Some(ls), Some(ds)) => {
                    let boosted = ls.saturating_add(16);
                    if boosted >= ds {
                        (Some(boosted), label_hits)
                    } else {
                        (Some(ds), full_hits)
                    }
                }
                (Some(ls), None) => (Some(ls.saturating_add(16)), label_hits),
                (None, Some(ds)) => (Some(ds), full_hits),
                (None, None) => (None, Vec::new()),
            };
            if let Some(score) = combined {
                scored.push((score, idx, chosen_hits));
            }
        }

        scored.sort_by(|a, b| Reverse(a.0).cmp(&Reverse(b.0)).then_with(|| a.1.cmp(&b.1)));
        for (_, idx, hits) in scored {
            filtered_indices.push(idx);
            match_indices_out.push(hits);
        }
    }

    let first_selectable = filtered_indices
        .iter()
        .position(|&idx| items.get(idx).is_some_and(|it| !quick_pick_item_is_separator(it)))
        .unwrap_or(0);
    if filtered_indices.is_empty()
        || *selected_index >= filtered_indices.len()
        || filtered_indices
            .get(*selected_index)
            .and_then(|&idx| items.get(idx))
            .is_some_and(quick_pick_item_is_separator)
    {
        *selected_index = first_selectable;
    }

    match_indices_out
}

/// Interactive overlay for `vscode.window.showQuickPick` and `vscode.window.showInputBox`
/// with `nucleo-matcher` fuzzy matching, match character highlighting, scrolling, and `TextInputState`.
pub struct PromptOverlay {
    active: Arc<RwLock<Option<ActivePromptUi>>>,
    pub last_action: Option<PromptUiAction>,
    last_font: RwLock<FontMetrics>,
    pub ime_composition: RwLock<Option<ImeComposition>>,
    pub ime_enabled: bool,
    match_indices: RwLock<Vec<Vec<usize>>>,
    scroll_offset: RwLock<usize>,
    input_state: RwLock<TextInputState>,
    clipboard: Arc<dyn ClipboardBackend>,
}

impl Default for PromptOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl PromptOverlay {
    pub fn new() -> Self {
        Self {
            active: Arc::new(RwLock::new(None)),
            last_action: None,
            last_font: RwLock::new(FontMetrics::default_monospace()),
            ime_composition: RwLock::new(None),
            ime_enabled: false,
            match_indices: RwLock::new(Vec::new()),
            scroll_offset: RwLock::new(0),
            input_state: RwLock::new(TextInputState::new()),
            clipboard: Arc::new(InMemoryClipboardBackend::new()),
        }
    }

    pub fn set_clipboard_backend(&mut self, backend: Arc<dyn ClipboardBackend>) {
        self.clipboard = backend;
    }

    pub fn match_indices(&self) -> Vec<Vec<usize>> {
        self.match_indices.read().clone()
    }

    pub fn scroll_offset(&self) -> usize {
        *self.scroll_offset.read()
    }

    fn sync_scroll_to_selection(&self, selected_index: usize, total: usize, max_visible: usize) {
        let mut scroll = self.scroll_offset.write();
        if total == 0 || max_visible == 0 {
            *scroll = 0;
            return;
        }
        let max_scroll = total.saturating_sub(max_visible);
        *scroll = (*scroll).min(max_scroll);
        if selected_index < *scroll {
            *scroll = selected_index;
        } else if selected_index >= *scroll + max_visible {
            *scroll = (selected_index + 1).saturating_sub(max_visible).min(max_scroll);
        }
    }

    /// Make item `item_index` of the open quick pick the active row and scroll it into view, like
    /// VS Code's `activeItems` (the theme picker opens on the current theme).
    pub fn set_quick_pick_active_item(&self, item_index: usize) {
        let mut guard = self.active.write();
        let Some(prompt) = guard.as_mut() else {
            return;
        };
        if let ActivePromptKind::QuickPick {
            items,
            filtered_indices,
            selected_index,
            ..
        } = &mut prompt.kind
        {
            let selectable = items
                .get(item_index)
                .is_some_and(|it| !quick_pick_item_is_separator(it));
            if let Some(pos) = filtered_indices
                .iter()
                .position(|&idx| idx == item_index)
                .filter(|_| selectable)
            {
                *selected_index = pos;
                *self.scroll_offset.write() = pos;
            }
        }
    }

    /// Report arrow-key selection changes of the open quick pick (`SelectQuickPickItem`).
    pub fn watch_selection(&self) {
        if let Some(prompt) = self.active.write().as_mut() {
            if let ActivePromptKind::QuickPick {
                has_on_did_select_item,
                ..
            } = &mut prompt.kind
            {
                *has_on_did_select_item = true;
            }
        }
    }

    pub fn open_builtin_quick_pick(
        &self,
        id: &str,
        title: Option<String>,
        place_holder: Option<String>,
        items: Vec<Value>,
    ) {
        let filtered_indices = (0..items.len()).collect();
        let first_sel = items
            .iter()
            .position(|it| !quick_pick_item_is_separator(it))
            .unwrap_or(0);
        *self.match_indices.write() = vec![Vec::new(); items.len()];
        *self.scroll_offset.write() = 0;
        *self.ime_composition.write() = None;
        self.input_state.write().reset_to_end("");
        *self.active.write() = Some(ActivePromptUi {
            id: id.to_string(),
            client_id: None,
            kind: ActivePromptKind::QuickPick {
                items,
                filtered_indices,
                selected_index: first_sel,
                picked_indices: HashSet::new(),
                can_pick_many: false,
                filter_query: String::new(),
                place_holder,
                title,
                has_on_did_select_item: false,
            },
        });
    }

    pub fn ime_cursor_area(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        let guard = self.active.read();
        let prompt = guard.as_ref()?;
        let dialog_rect = Self::compute_dialog_bounds(bounds);
        if !dialog_rect.is_finite_positive() || !font.is_finite() {
            return None;
        }
        let mut cur_y = dialog_rect.min_y() + 8.0;
        let title_opt = match &prompt.kind {
            ActivePromptKind::QuickPick { title, .. } | ActivePromptKind::InputBox { title, .. } => {
                title.as_deref()
            }
        };
        if title_opt.is_some_and(|s| !s.is_empty()) {
            cur_y = (cur_y + font.line_height + 6.0).min(dialog_rect.max_y());
        }
        let input_h = 30.0f32.min((dialog_rect.max_y() - cur_y).max(0.0));
        let input_rect = Rect::from_xywh(
            dialog_rect.min_x() + 10.0,
            cur_y,
            (dialog_rect.width() - 20.0).max(0.0),
            input_h,
        )
        .clamp_to_bounds(dialog_rect);
        let typed = match &prompt.kind {
            ActivePromptKind::QuickPick { filter_query, .. } => filter_query.clone(),
            ActivePromptKind::InputBox {
                input_text,
                password,
                ..
            } => {
                if *password {
                    "*".repeat(input_text.chars().count())
                } else {
                    input_text.clone()
                }
            }
        };
        let base_w = font.line_full_width(&typed, 4);
        let preedit_w = self
            .ime_composition
            .read()
            .as_ref()
            .filter(|c| !c.text.is_empty())
            .map_or(0.0, |c| {
                let (_, sel_end) = c.selection_range();
                font.line_prefix_width(&c.text, sel_end, 4)
            });
        let caret_x = (input_rect.min_x() + 8.0 + base_w + preedit_w)
            .clamp(input_rect.min_x(), (input_rect.max_x() - 2.0).max(input_rect.min_x()));
        Some(Rect::from_xywh(
            caret_x,
            input_rect.min_y(),
            font.char_width.max(2.0),
            input_rect.height().max(font.line_height),
        ))
    }

    pub fn weak_state(&self) -> Weak<RwLock<Option<ActivePromptUi>>> {
        Arc::downgrade(&self.active)
    }

    pub fn is_open(&self) -> bool {
        self.active.read().is_some()
    }

    pub fn active_prompt(&self) -> Option<ActivePromptUi> {
        self.active.read().clone()
    }

    pub fn set_validation_message_for(&self, prompt_id: &str, msg: Option<String>) {
        let mut guard = self.active.write();
        if let Some(active) = guard.as_mut() {
            if active.id == prompt_id {
                active.set_validation_message(msg);
            }
        }
    }

    /// Synchronize with active prompts from `ExtHostWindowManager`.
    /// Preserves local interactive typing/selection state when the current prompt ID remains active,
    /// and preserves active `"local:"` workbench prompts when no extension host prompt is active.
    pub fn sync_prompts(&self, active_prompts: &[ExtPromptState]) {
        let next = active_prompts.iter().find(|p| !p.resolved);
        let mut guard = self.active.write();
        if guard
            .as_ref()
            .is_some_and(|cur| cur.id.starts_with("builtin:"))
        {
            return;
        }
        match next {
            None => {
                if guard
                    .as_ref()
                    .is_some_and(|p| p.id.starts_with("local:") || p.id.starts_with("qi:"))
                {
                    return;
                }
                if guard.is_some() {
                    *self.match_indices.write() = Vec::new();
                    *self.scroll_offset.write() = 0;
                    *self.ime_composition.write() = None;
                    self.input_state.write().reset_to_end("");
                }
                *guard = None;
            }
            Some(ext) => {
                let same_id = guard.as_ref().is_some_and(|cur| cur.id == ext.id);
                if !same_id {
                    let next_ui = ActivePromptUi::from_ext(ext);
                    *self.scroll_offset.write() = 0;
                    *self.ime_composition.write() = None;
                    match &next_ui.kind {
                        ActivePromptKind::QuickPick {
                            items,
                            filter_query,
                            ..
                        } => {
                            *self.match_indices.write() = vec![Vec::new(); items.len()];
                            self.input_state.write().reset_to_end(filter_query);
                        }
                        ActivePromptKind::InputBox { input_text, .. } => {
                            *self.match_indices.write() = Vec::new();
                            self.input_state.write().reset_to_end(input_text);
                        }
                    }
                    *guard = Some(next_ui);
                }
            }
        }
    }

    /// Synchronize stateful `createQuickPick` / `createInputBox` instances from `ExtHostWindowManager`.
    pub fn sync_quick_inputs(&self, inputs: &[ExtQuickInputState]) {
        let visible = inputs.iter().rfind(|qi| qi.visible && !qi.disposed);
        let mut guard = self.active.write();
        if guard.as_ref().is_some_and(|cur| {
            cur.id.starts_with("builtin:")
                || cur.id.starts_with("local:")
                || (!cur.id.starts_with("qi:") && !cur.id.is_empty())
        }) {
            return;
        }
        match visible {
            None => {
                if guard.as_ref().is_some_and(|cur| cur.id.starts_with("qi:")) {
                    *guard = None;
                }
            }
            Some(qi) => {
                let ui_id = format!("qi:{}", qi.id);
                let st = &qi.state;
                let title_raw = st.get("title").and_then(|v| v.as_str());
                let step = st.get("step").and_then(|v| v.as_u64());
                let total_steps = st.get("totalSteps").and_then(|v| v.as_u64());
                let title_with_step = match (title_raw, step, total_steps) {
                    (Some(t), Some(s), Some(tot)) => Some(format!("{t} ({s}/{tot})")),
                    (None, Some(s), Some(tot)) => Some(format!("Step {s}/{tot}")),
                    (t, _, _) => t.map(ToString::to_string),
                };
                let value = st
                    .get("value")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let placeholder = st
                    .get("placeholder")
                    .or_else(|| st.get("placeHolder"))
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let prompt_text = st
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let password = st
                    .get("password")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let can_pick_many = st
                    .get("canSelectMany")
                    .or_else(|| st.get("canPickMany"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let validation_message = st.get("validationMessage").and_then(|v| {
                    v.as_str()
                        .or_else(|| v.get("message").and_then(|m| m.as_str()))
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                });
                let qi_items: Vec<Value> = st
                    .get("items")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let is_quick_pick = qi.kind.eq_ignore_ascii_case("quickPick");

                let same_id = guard.as_ref().is_some_and(|cur| cur.id == ui_id);
                if same_id {
                    if let Some(cur) = guard.as_mut() {
                        match (&mut cur.kind, is_quick_pick) {
                            (
                                ActivePromptKind::QuickPick {
                                    items,
                                    filtered_indices,
                                    selected_index,
                                    can_pick_many: cur_many,
                                    filter_query,
                                    place_holder,
                                    title,
                                    ..
                                },
                                true,
                            ) => {
                                *items = qi_items;
                                *cur_many = can_pick_many;
                                *place_holder = placeholder;
                                *title = title_with_step;
                                if !value.is_empty() && filter_query.is_empty() {
                                    *filter_query = value;
                                }
                                let hits = refilter_quick_pick(
                                    items,
                                    filter_query,
                                    filtered_indices,
                                    selected_index,
                                );
                                *self.match_indices.write() = hits;
                                *self.scroll_offset.write() = 0;
                            }
                            (
                                ActivePromptKind::InputBox {
                                    prompt,
                                    place_holder,
                                    password: cur_pw,
                                    title,
                                    validation_message: cur_val,
                                    ..
                                },
                                false,
                            ) => {
                                *prompt = prompt_text;
                                *place_holder = placeholder;
                                *cur_pw = password;
                                *title = title_with_step;
                                *cur_val = validation_message;
                            }
                            _ => {}
                        }
                    }
                } else {
                    *self.ime_composition.write() = None;
                    let kind = if is_quick_pick {
                        let mut filtered_indices = Vec::new();
                        let mut selected_index = 0;
                        let hits = refilter_quick_pick(
                            &qi_items,
                            &value,
                            &mut filtered_indices,
                            &mut selected_index,
                        );
                        *self.match_indices.write() = hits;
                        *self.scroll_offset.write() = 0;
                        self.input_state.write().reset_to_end(&value);
                        ActivePromptKind::QuickPick {
                            items: qi_items,
                            filtered_indices,
                            selected_index,
                            picked_indices: HashSet::new(),
                            can_pick_many,
                            filter_query: value,
                            place_holder: placeholder,
                            title: title_with_step,
                            has_on_did_select_item: true,
                        }
                    } else {
                        *self.match_indices.write() = Vec::new();
                        *self.scroll_offset.write() = 0;
                        self.input_state.write().reset_to_end(&value);
                        ActivePromptKind::InputBox {
                            prompt: prompt_text,
                            place_holder: placeholder,
                            input_text: value,
                            password,
                            title: title_with_step,
                            has_validate_input: false,
                            validation_message,
                        }
                    };
                    *guard = Some(ActivePromptUi {
                        id: ui_id,
                        client_id: None,
                        kind,
                    });
                }
            }
        }
    }

    pub fn open_local_quick_pick(
        &self,
        local_id: &str,
        title: Option<String>,
        place_holder: Option<String>,
        items: Vec<Value>,
    ) {
        let id = if local_id.starts_with("local:") {
            local_id.to_string()
        } else {
            format!("local:{}", local_id)
        };
        let filtered_indices = (0..items.len()).collect();
        let first_sel = items
            .iter()
            .position(|it| !quick_pick_item_is_separator(it))
            .unwrap_or(0);
        *self.match_indices.write() = vec![Vec::new(); items.len()];
        *self.scroll_offset.write() = 0;
        *self.ime_composition.write() = None;
        self.input_state.write().reset_to_end("");
        let mut guard = self.active.write();
        *guard = Some(ActivePromptUi {
            id,
            client_id: None,
            kind: ActivePromptKind::QuickPick {
                items,
                filtered_indices,
                selected_index: first_sel,
                picked_indices: HashSet::new(),
                can_pick_many: false,
                filter_query: String::new(),
                place_holder,
                title,
                has_on_did_select_item: false,
            },
        });
    }

    pub fn open_local_input_box(
        &self,
        local_id: &str,
        title: Option<String>,
        prompt: Option<String>,
        place_holder: Option<String>,
        value: Option<String>,
    ) {
        let id = if local_id.starts_with("local:") {
            local_id.to_string()
        } else {
            format!("local:{}", local_id)
        };
        let initial = value.unwrap_or_default();
        *self.match_indices.write() = Vec::new();
        *self.scroll_offset.write() = 0;
        *self.ime_composition.write() = None;
        self.input_state.write().reset_to_end(&initial);
        let mut guard = self.active.write();
        *guard = Some(ActivePromptUi {
            id,
            client_id: None,
            kind: ActivePromptKind::InputBox {
                prompt,
                place_holder,
                input_text: initial,
                password: false,
                title,
                has_validate_input: false,
                validation_message: None,
            },
        });
    }

    pub fn close_local_prompt(&self) {
        let mut guard = self.active.write();
        if guard.as_ref().is_some_and(|p| p.id.starts_with("local:")) {
            *guard = None;
        }
    }

    /// Enable or disable password masking on the currently open input box prompt.
    pub fn set_password_mode(&self, enabled: bool) {
        let mut guard = self.active.write();
        if let Some(active) = guard.as_mut() {
            if let ActivePromptKind::InputBox { password, .. } = &mut active.kind {
                *password = enabled;
            }
        }
    }

    pub fn compute_dialog_bounds(bounds: Rect) -> Rect {
        if !bounds.is_finite_positive() {
            return Rect::zero();
        }
        let margin_x = 40.0f32.min(bounds.width() * 0.15);
        let w = (560.0f32).min((bounds.width() - margin_x).max(bounds.width().min(180.0)));
        let h = (300.0f32).min((bounds.height() - 48.0).max(bounds.height().min(120.0)));
        let x = bounds.min_x() + ((bounds.width() - w) * 0.5).max(0.0);
        let y = bounds.min_y() + (36.0f32).min((bounds.height() - h).max(0.0));
        Rect::from_xywh(x, y, w, h).clamp_to_bounds(bounds)
    }

    pub fn accessibility_node(&self, bounds: Rect, font: &FontMetrics) -> Option<AccessibleNode> {
        let guard = self.active.read();
        let prompt = guard.as_ref()?;
        let dialog_rect = Self::compute_dialog_bounds(bounds);

        match &prompt.kind {
            ActivePromptKind::QuickPick {
                items,
                filtered_indices,
                selected_index,
                filter_query,
                place_holder,
                title,
                ..
            } => {
                let header_h = if title.as_deref().is_some_and(|s| !s.is_empty()) {
                    font.line_height + 6.0
                } else {
                    0.0
                };
                let input_y = dialog_rect.min_y() + 8.0 + header_h;
                let input_h = 30.0f32.min((dialog_rect.max_y() - input_y).max(0.0));
                let input_rect = Rect::from_xywh(
                    dialog_rect.min_x() + 10.0,
                    input_y,
                    (dialog_rect.width() - 20.0).max(0.0),
                    input_h,
                )
                .clamp_to_bounds(dialog_rect);
                let dialog_name = title
                    .as_deref()
                    .or(place_holder.as_deref())
                    .unwrap_or("Quick Pick");
                let mut dialog = AccessibleNode::new(
                    "workbench.prompt.quickPick",
                    AccessibleRole::Dialog,
                    dialog_name,
                    dialog_rect,
                );
                dialog.add_child(
                    AccessibleNode::new(
                        "prompt.quickPick.input",
                        AccessibleRole::TextInput,
                        place_holder.as_deref().unwrap_or("Filter items"),
                        input_rect,
                    )
                    .with_value(filter_query.clone())
                    .with_focused(true)
                    .with_action("input"),
                );

                let list_y = (input_rect.max_y() + 6.0).min(dialog_rect.max_y());
                let list_rect = Rect::from_xywh(
                    dialog_rect.min_x(),
                    list_y,
                    dialog_rect.width(),
                    (dialog_rect.max_y() - list_y).max(0.0),
                )
                .clamp_to_bounds(dialog_rect);
                let mut list_node = AccessibleNode::new(
                    "prompt.quickPick.list",
                    AccessibleRole::List,
                    "Quick Pick Items",
                    list_rect,
                );
                let row_h = (font.line_height + 10.0).max(24.0);
                for (vis_idx, &item_idx) in filtered_indices.iter().enumerate() {
                    let row_y = list_y + vis_idx as f32 * row_h;
                    if row_y >= dialog_rect.max_y() {
                        break;
                    }
                    let row_rect = Rect::from_xywh(
                        dialog_rect.min_x() + 4.0,
                        row_y,
                        (dialog_rect.width() - 8.0).max(0.0),
                        row_h,
                    )
                    .clamp_to_bounds(dialog_rect);
                    if let Some(item) = items.get(item_idx) {
                        let label = quick_pick_item_label(item);
                        let mut item_node = AccessibleNode::new(
                            format!("prompt.quickPick.item.{}", vis_idx),
                            AccessibleRole::ListItem,
                            label,
                            row_rect,
                        )
                        .with_selected(vis_idx == *selected_index)
                        .with_action("select");
                        if let Some(desc) = quick_pick_item_description(item) {
                            item_node = item_node.with_description(desc);
                        }
                        list_node.add_child(item_node);
                    }
                }
                dialog.add_child(list_node);
                Some(dialog)
            }
            ActivePromptKind::InputBox {
                prompt: prompt_text,
                place_holder,
                input_text,
                password,
                title,
                validation_message,
                ..
            } => {
                let header_h = if title.as_deref().is_some_and(|s| !s.is_empty()) {
                    font.line_height + 6.0
                } else {
                    0.0
                };
                let input_y = dialog_rect.min_y() + 10.0 + header_h;
                let input_h = 30.0f32.min((dialog_rect.max_y() - input_y).max(0.0));
                let input_rect = Rect::from_xywh(
                    dialog_rect.min_x() + 12.0,
                    input_y,
                    (dialog_rect.width() - 24.0).max(0.0),
                    input_h,
                )
                .clamp_to_bounds(dialog_rect);
                let dialog_name = title
                    .as_deref()
                    .or(prompt_text.as_deref())
                    .or(place_holder.as_deref())
                    .unwrap_or("Input Box");
                let mut dialog = AccessibleNode::new(
                    "workbench.prompt.inputBox",
                    AccessibleRole::Dialog,
                    dialog_name,
                    dialog_rect,
                );
                let val = if *password {
                    "*".repeat(input_text.chars().count())
                } else {
                    input_text.clone()
                };
                dialog.add_child(
                    AccessibleNode::new(
                        "prompt.inputBox.input",
                        AccessibleRole::TextInput,
                        prompt_text.as_deref().unwrap_or("Input"),
                        input_rect,
                    )
                    .with_value(val)
                    .with_focused(true)
                    .with_action("input"),
                );
                if let Some(p_txt) = prompt_text {
                    let p_rect = Rect::from_xywh(
                        dialog_rect.min_x() + 10.0,
                        (input_rect.max_y() + 6.0).min(dialog_rect.max_y()),
                        (dialog_rect.width() - 20.0).max(0.0),
                        font.line_height,
                    )
                    .clamp_to_bounds(dialog_rect);
                    dialog.add_child(AccessibleNode::new(
                        "prompt.inputBox.prompt",
                        AccessibleRole::StaticText,
                        p_txt.clone(),
                        p_rect,
                    ));
                }
                if let Some(err) = validation_message {
                    let e_rect = Rect::from_xywh(
                        dialog_rect.min_x() + 10.0,
                        (input_rect.max_y() + font.line_height + 10.0).min(dialog_rect.max_y()),
                        (dialog_rect.width() - 20.0).max(0.0),
                        font.line_height,
                    )
                    .clamp_to_bounds(dialog_rect);
                    dialog.add_child(AccessibleNode::new(
                        "prompt.inputBox.validation",
                        AccessibleRole::StaticText,
                        err.clone(),
                        e_rect,
                    ));
                }
                Some(dialog)
            }
        }
    }
}

impl View for PromptOverlay {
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
        *self.last_font.write() = font.clone();
        let guard = self.active.read();
        let Some(prompt) = guard.as_ref() else {
            return;
        };

        let dialog_rect = Self::compute_dialog_bounds(bounds);
        if dialog_rect.width() <= 0.0 || dialog_rect.height() <= 0.0 {
            return;
        }

        // Dim backdrop
        scene.push_finite_quad(
            Quad::new(bounds).with_background(Rgba::new(0.0, 0.0, 0.0, 0.35)),
        );

        scene.push_shadow(Shadow {
            bounds: dialog_rect,
            offset: Point::new(0.0, 6.0),
            blur: 16.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.4),
        });

        scene.push_finite_quad(
            Quad::new(dialog_rect)
                .with_background(theme.command_palette_bg)
                .with_border(theme.command_palette_border, 1.0)
                .with_corner_radius(6.0),
        );
        theme.push_contrast_outline(scene, dialog_rect, true);
        let ime_guard = self.ime_composition.read();
        let active_preedit = ime_guard.as_ref().filter(|c| !c.text.is_empty());

        match &prompt.kind {
            ActivePromptKind::QuickPick {
                items,
                filtered_indices,
                selected_index,
                picked_indices,
                can_pick_many,
                filter_query,
                place_holder,
                title,
                ..
            } => {
                let mut cur_y = dialog_rect.min_y() + 8.0;
                if let Some(t) = title.as_deref().filter(|s| !s.is_empty()) {
                    let t_rect = Rect::from_xywh(
                        dialog_rect.min_x() + 12.0,
                        cur_y,
                        (dialog_rect.width() - 24.0).max(0.0),
                        font.line_height,
                    )
                    .clamp_to_bounds(dialog_rect);
                    if t_rect.width() > 0.0 && t_rect.height() > 0.0 {
                        let _ = push_label_glyph_runs(
                            scene,
                            t,
                            t_rect.origin,
                            t_rect,
                            font,
                            font.font_size * 0.9,
                            theme.sidebar_header_fg,
                            false,
                            false,
                            false,
                        );
                    }
                    cur_y = (t_rect.max_y() + 6.0).min(dialog_rect.max_y());
                }

                let input_h = 30.0f32.min((dialog_rect.max_y() - cur_y).max(0.0));
                let input_rect = Rect::from_xywh(
                    dialog_rect.min_x() + 10.0,
                    cur_y,
                    (dialog_rect.width() - 20.0).max(0.0),
                    input_h,
                )
                .clamp_to_bounds(dialog_rect);
                scene.push_finite_quad(
                    Quad::new(input_rect)
                        .with_background(theme.widgets.input_bg)
                        .with_border(theme.focus_border, 1.0)
                        .with_corner_radius(3.0),
                );

                let (display_str, display_color) = if !filter_query.is_empty() {
                    (filter_query.clone(), theme.command_palette_fg)
                } else if active_preedit.is_some() {
                    (String::new(), theme.command_palette_fg)
                } else if let Some(ph) = place_holder {
                    (ph.clone(), theme.tab_inactive_fg)
                } else {
                    (String::new(), theme.command_palette_fg)
                };

                let tx = (input_rect.min_x() + 8.0).min(input_rect.max_x());
                let ty =
                    input_rect.min_y() + ((input_rect.height() - font.line_height) * 0.5).max(0.0);
                let avail_w = (input_rect.max_x() - tx - 6.0).max(0.0);
                let tr = Rect::from_xywh(
                    tx,
                    ty,
                    avail_w,
                    font.line_height.min(input_rect.height()),
                )
                .clamp_to_bounds(input_rect);
                if !display_str.is_empty() && avail_w > 0.0 {
                    scene.push_finite_text(
                        GlyphRun::new(display_str, Point::new(tx, ty), tr, display_color, font.font_size)
                            .with_font_metrics(font),
                    );
                }
                if let Some(comp) = active_preedit {
                    let pre_x = tx + font.line_full_width(filter_query, 4);
                    render_ime_preedit(
                        scene,
                        comp,
                        pre_x,
                        ty,
                        input_rect,
                        font,
                        theme.command_palette_fg,
                        theme.command_palette_fg,
                        theme.editor_cursor,
                    );
                }

                let list_y = (input_rect.max_y() + 6.0).min(dialog_rect.max_y());
                let list_rect = Rect::from_xywh(
                    dialog_rect.min_x(),
                    list_y,
                    dialog_rect.width(),
                    (dialog_rect.max_y() - list_y).max(0.0),
                )
                .clamp_to_bounds(dialog_rect);
                let row_h = (font.line_height + 10.0).max(24.0);
                let max_visible = (list_rect.height() / row_h).floor().max(1.0) as usize;
                let total_rows = filtered_indices.len();
                let max_scroll = total_rows.saturating_sub(max_visible);
                let scroll_offset = (*self.scroll_offset.read()).min(max_scroll);
                let match_indices_guard = self.match_indices.read();

                scene.push_clip(list_rect);
                for (vis_pos, (actual_vis_idx, &item_idx)) in filtered_indices
                    .iter()
                    .enumerate()
                    .skip(scroll_offset)
                    .take(max_visible)
                    .enumerate()
                {
                    let row_y = list_y + vis_pos as f32 * row_h;
                    if row_y >= list_rect.max_y() {
                        break;
                    }
                    let row_rect = Rect::from_xywh(
                        dialog_rect.min_x() + 6.0,
                        row_y,
                        (dialog_rect.width() - 12.0).max(0.0),
                        row_h.min((list_rect.max_y() - row_y).max(0.0)),
                    )
                    .clamp_to_bounds(list_rect);
                    if row_rect.height() <= 0.0 || row_rect.width() <= 0.0 {
                        break;
                    }
                    let Some(item) = items.get(item_idx) else {
                        continue;
                    };
                    if quick_pick_item_is_separator(item) {
                        let sep_label = quick_pick_item_label(item);
                        let sep_x = (row_rect.min_x() + 8.0).min(row_rect.max_x());
                        let sep_size = font.font_size * 0.8;
                        let sep_w = font.text_width_sized(&sep_label, sep_size);
                        if !sep_label.is_empty() {
                            scene.push_finite_text(
                                GlyphRun::new(
                                    sep_label,
                                    Point::new(
                                        sep_x,
                                        row_rect.min_y()
                                            + ((row_rect.height() - font.line_height) * 0.5).max(0.0),
                                    ),
                                    row_rect,
                                    theme.chrome.description_fg,
                                    sep_size,
                                )
                                .with_font_metrics(font),
                            );
                        }
                        let rule_x = (sep_x + sep_w + 8.0).min(row_rect.max_x());
                        let rule_w = (row_rect.max_x() - rule_x - 6.0).max(0.0);
                        if rule_w > 4.0 {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(
                                    rule_x,
                                    row_rect.min_y() + row_rect.height() * 0.5,
                                    rule_w,
                                    1.0,
                                ))
                                .with_background(theme.command_palette_border),
                            );
                        }
                        continue;
                    }

                    let is_sel = actual_vis_idx == *selected_index;
                    if is_sel {
                        scene.push_finite_quad(
                            Quad::new(row_rect)
                                .with_background(theme.command_palette_selected_bg)
                                .with_corner_radius(3.0),
                        );
                    }
                    let label = quick_pick_item_label(item);
                    let desc = item
                        .get("description")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let prefix_offset = if *can_pick_many { 4usize } else { 0usize };
                    let mut text = if *can_pick_many {
                        let mark = if picked_indices.contains(&item_idx) {
                            "[x] "
                        } else {
                            "[ ] "
                        };
                        format!("{}{}", mark, label)
                    } else {
                        label
                    };
                    if let Some(d) = desc {
                        text.push_str("  —  ");
                        text.push_str(d);
                    }
                    let tx = (row_rect.min_x() + 8.0).min(row_rect.max_x());
                    let ty = row_rect.min_y()
                        + ((row_rect.height() - font.line_height) * 0.5).max(0.0);
                    let tr = Rect::from_xywh(
                        tx,
                        ty,
                        (row_rect.max_x() - tx - 6.0).max(0.0),
                        font.line_height.min(row_rect.height()),
                    )
                    .clamp_to_bounds(row_rect);
                    let adjusted_hits: Vec<usize> = match_indices_guard
                        .get(actual_vis_idx)
                        .map(|v| v.iter().map(|&i| i + prefix_offset).collect())
                        .unwrap_or_default();
                    render_highlighted_text(
                        scene,
                        &text,
                        &adjusted_hits,
                        Point::new(tx, ty),
                        tr,
                        font,
                        font.font_size,
                        theme.command_palette_fg,
                        theme.activity_bar_active_border,
                    );
                }
                theme.push_scrollbar(
                    scene,
                    list_rect,
                    total_rows as f32 * row_h,
                    scroll_offset as f32 * row_h,
                );
                scene.pop_clip();
            }
            ActivePromptKind::InputBox {
                prompt: prompt_text,
                place_holder,
                input_text,
                password,
                title,
                validation_message,
                ..
            } => {
                let mut cur_y = dialog_rect.min_y() + 10.0;
                if let Some(t) = title.as_deref().filter(|s| !s.is_empty()) {
                    let t_rect = Rect::from_xywh(
                        dialog_rect.min_x() + 12.0,
                        cur_y,
                        (dialog_rect.width() - 24.0).max(0.0),
                        font.line_height,
                    )
                    .clamp_to_bounds(dialog_rect);
                    let _ = push_label_glyph_runs(
                        scene,
                        t,
                        t_rect.origin,
                        t_rect,
                        font,
                        font.font_size * 0.9,
                        theme.sidebar_header_fg,
                        false,
                        false,
                        false,
                    );
                    cur_y = (t_rect.max_y() + 6.0).min(dialog_rect.max_y());
                }

                let input_h = 30.0f32.min((dialog_rect.max_y() - cur_y).max(0.0));
                let input_rect = Rect::from_xywh(
                    dialog_rect.min_x() + 12.0,
                    cur_y,
                    (dialog_rect.width() - 24.0).max(0.0),
                    input_h,
                )
                .clamp_to_bounds(dialog_rect);
                let border_color = if validation_message.is_some() {
                    theme.editor_error_foreground
                } else {
                    theme.focus_border
                };
                scene.push_finite_quad(
                    Quad::new(input_rect)
                        .with_background(theme.widgets.input_bg)
                        .with_border(border_color, 1.0)
                        .with_corner_radius(3.0),
                );

                let (shown, color) = if !input_text.is_empty() {
                    let s = if *password {
                        "*".repeat(input_text.chars().count())
                    } else {
                        input_text.clone()
                    };
                    (s, theme.command_palette_fg)
                } else if active_preedit.is_some() {
                    (String::new(), theme.command_palette_fg)
                } else if let Some(ph) = place_holder {
                    (ph.clone(), theme.tab_inactive_fg)
                } else {
                    (String::new(), theme.command_palette_fg)
                };

                if input_rect.width() > 8.0 && input_rect.height() > 0.0 {
                    let tx = (input_rect.min_x() + 8.0).min(input_rect.max_x());
                    let ty = input_rect.min_y()
                        + ((input_rect.height() - font.line_height) * 0.5).max(0.0);
                    let tr = Rect::from_xywh(
                        tx,
                        ty,
                        (input_rect.max_x() - tx - 6.0).max(0.0),
                        font.line_height.min(input_rect.height()),
                    )
                    .clamp_to_bounds(input_rect);
                    if !shown.is_empty() {
                        scene.push_finite_text(
                            GlyphRun::new(shown, Point::new(tx, ty), tr, color, font.font_size)
                                .with_font_metrics(font),
                        );
                    }
                    if let Some(comp) = active_preedit {
                        let base = if *password {
                            "*".repeat(input_text.chars().count())
                        } else {
                            input_text.clone()
                        };
                        let pre_x = tx + font.line_full_width(&base, 4);
                        render_ime_preedit(
                            scene,
                            comp,
                            pre_x,
                            ty,
                            input_rect,
                            font,
                            theme.command_palette_fg,
                            theme.command_palette_fg,
                            theme.editor_cursor,
                        );
                    }
                }

                cur_y = (input_rect.max_y() + 8.0).min(dialog_rect.max_y());
                if let Some(p_txt) = prompt_text.as_deref().filter(|s| !s.is_empty()) {
                    let pr = Rect::from_xywh(
                        dialog_rect.min_x() + 12.0,
                        cur_y,
                        (dialog_rect.width() - 24.0).max(0.0),
                        font.line_height.min((dialog_rect.max_y() - cur_y).max(0.0)),
                    )
                    .clamp_to_bounds(dialog_rect);
                    if pr.width() > 0.0 && pr.height() > 0.0 {
                        let _ = push_label_glyph_runs(
                            scene,
                            p_txt,
                            pr.origin,
                            pr,
                            font,
                            font.font_size * 0.9,
                            theme.tab_inactive_fg,
                            false,
                            false,
                            false,
                        );
                    }
                    cur_y = (pr.max_y() + 6.0).min(dialog_rect.max_y());
                }

                if let Some(err) = validation_message.as_deref().filter(|s| !s.is_empty()) {
                    let er = Rect::from_xywh(
                        dialog_rect.min_x() + 12.0,
                        cur_y,
                        (dialog_rect.width() - 24.0).max(0.0),
                        font.line_height.min((dialog_rect.max_y() - cur_y).max(0.0)),
                    )
                    .clamp_to_bounds(dialog_rect);
                    if er.width() > 0.0 && er.height() > 0.0 {
                        let _ = push_label_glyph_runs(
                            scene,
                            err,
                            er.origin,
                            er,
                            font,
                            font.font_size * 0.9,
                            theme.editor_error_foreground,
                            false,
                            false,
                            false,
                        );
                    }
                }
            }
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !self.is_open() {
            return EventResult::Ignored;
        }
        let dialog_rect = Self::compute_dialog_bounds(bounds);
        let font = self.last_font.read().clone();

        match event {
            InputEvent::KeyDown(key) => {
                let mut guard = self.active.write();
                let Some(prompt) = guard.as_mut() else {
                    return EventResult::Ignored;
                };
                if key.key == KeyCode::Escape {
                    let id = prompt.id.clone();
                    *guard = None;
                    self.last_action = Some(PromptUiAction::Cancel { id });
                    return EventResult::Consumed;
                }

                match &mut prompt.kind {
                    ActivePromptKind::QuickPick {
                        items,
                        filtered_indices,
                        selected_index,
                        picked_indices,
                        can_pick_many,
                        filter_query,
                        title,
                        has_on_did_select_item,
                        ..
                    } => {
                        let header_h = if title.as_deref().is_some_and(|s| !s.is_empty()) {
                            font.line_height + 6.0
                        } else {
                            0.0
                        };
                        let list_h = (dialog_rect.height() - (8.0 + header_h + 30.0 + 6.0)).max(24.0);
                        let row_h = (font.line_height + 10.0).max(24.0);
                        let max_visible = (list_h / row_h).floor().max(1.0) as usize;
                        match &key.key {
                            KeyCode::ArrowDown => {
                                if !filtered_indices.is_empty() {
                                    let len = filtered_indices.len();
                                    for step in 1..=len {
                                        let cand = (*selected_index + step) % len;
                                        if items
                                            .get(filtered_indices[cand])
                                            .is_some_and(|it| !quick_pick_item_is_separator(it))
                                        {
                                            *selected_index = cand;
                                            break;
                                        }
                                    }
                                    self.sync_scroll_to_selection(*selected_index, len, max_visible);
                                    if *has_on_did_select_item {
                                        if let Some(item) = filtered_indices
                                            .get(*selected_index)
                                            .and_then(|&i| items.get(i))
                                        {
                                            self.last_action =
                                                Some(PromptUiAction::SelectQuickPickItem {
                                                    id: prompt.id.clone(),
                                                    client_id: prompt.client_id.clone(),
                                                    item: item.clone(),
                                                });
                                        }
                                    }
                                }
                                EventResult::Consumed
                            }
                            KeyCode::ArrowUp => {
                                if !filtered_indices.is_empty() {
                                    let len = filtered_indices.len();
                                    for step in 1..=len {
                                        let cand = (*selected_index + len - (step % len)) % len;
                                        if items
                                            .get(filtered_indices[cand])
                                            .is_some_and(|it| !quick_pick_item_is_separator(it))
                                        {
                                            *selected_index = cand;
                                            break;
                                        }
                                    }
                                    self.sync_scroll_to_selection(*selected_index, len, max_visible);
                                    if *has_on_did_select_item {
                                        if let Some(item) = filtered_indices
                                            .get(*selected_index)
                                            .and_then(|&i| items.get(i))
                                        {
                                            self.last_action =
                                                Some(PromptUiAction::SelectQuickPickItem {
                                                    id: prompt.id.clone(),
                                                    client_id: prompt.client_id.clone(),
                                                    item: item.clone(),
                                                });
                                        }
                                    }
                                }
                                EventResult::Consumed
                            }
                            KeyCode::Space
                                if *can_pick_many
                                    && !key.modifiers.ctrl
                                    && !key.modifiers.alt
                                    && !key.modifiers.meta =>
                            {
                                if let Some(&item_idx) = filtered_indices.get(*selected_index) {
                                    if items
                                        .get(item_idx)
                                        .is_some_and(|it| !quick_pick_item_is_separator(it))
                                        && !picked_indices.insert(item_idx)
                                    {
                                        picked_indices.remove(&item_idx);
                                    }
                                }
                                EventResult::Consumed
                            }
                            KeyCode::Enter => {
                                let response_opt = if *can_pick_many {
                                    let selected: Vec<Value> = items
                                        .iter()
                                        .enumerate()
                                        .filter(|(idx, _)| picked_indices.contains(idx))
                                        .map(|(_, item)| item.clone())
                                        .collect();
                                    if selected.is_empty() {
                                        filtered_indices
                                            .get(*selected_index)
                                            .and_then(|&idx| items.get(idx))
                                            .filter(|it| !quick_pick_item_is_separator(it))
                                            .map(|item| Value::Array(vec![item.clone()]))
                                    } else {
                                        Some(Value::Array(selected))
                                    }
                                } else {
                                    filtered_indices
                                        .get(*selected_index)
                                        .and_then(|&idx| items.get(idx))
                                        .filter(|it| !quick_pick_item_is_separator(it))
                                        .cloned()
                                };
                                if let Some(value) = response_opt {
                                    let id = prompt.id.clone();
                                    *guard = None;
                                    self.last_action =
                                        Some(PromptUiAction::SubmitQuickPick { id, value });
                                }
                                EventResult::Consumed
                            }
                            _ => {
                                let cb: &dyn ClipboardBackend = self.clipboard.as_ref();
                                let out = self.input_state.write().handle_key_down(
                                    filter_query,
                                    key,
                                    Some(cb),
                                );
                                if out.changed {
                                    let hits = refilter_quick_pick(
                                        items,
                                        filter_query,
                                        filtered_indices,
                                        selected_index,
                                    );
                                    *self.match_indices.write() = hits;
                                    *self.scroll_offset.write() = 0;
                                    if prompt.id.starts_with("qi:") {
                                        self.last_action =
                                            Some(PromptUiAction::QuickInputValueChanged {
                                                id: prompt.id.clone(),
                                                value: filter_query.clone(),
                                            });
                                    }
                                }
                                EventResult::Consumed
                            }
                        }
                    }
                    ActivePromptKind::InputBox {
                        input_text,
                        has_validate_input,
                        validation_message,
                        ..
                    } => match &key.key {
                        KeyCode::Enter => {
                            if validation_message.as_deref().is_some_and(|m| !m.is_empty()) {
                                return EventResult::Consumed;
                            }
                            let id = prompt.id.clone();
                            let value = input_text.clone();
                            *guard = None;
                            self.last_action = Some(PromptUiAction::SubmitInputBox { id, value });
                            EventResult::Consumed
                        }
                        _ => {
                            let cb: &dyn ClipboardBackend = self.clipboard.as_ref();
                            let out = self.input_state.write().handle_key_down(
                                input_text,
                                key,
                                Some(cb),
                            );
                            if out.changed {
                                if prompt.id.starts_with("qi:") {
                                    self.last_action =
                                        Some(PromptUiAction::QuickInputValueChanged {
                                            id: prompt.id.clone(),
                                            value: input_text.clone(),
                                        });
                                } else if *has_validate_input {
                                    self.last_action = Some(PromptUiAction::ValidateInput {
                                        id: prompt.id.clone(),
                                        client_id: prompt.client_id.clone(),
                                        value: input_text.clone(),
                                    });
                                }
                            }
                            EventResult::Consumed
                        }
                    },
                }
            }
            InputEvent::MouseDown(mouse) => {
                let mut guard = self.active.write();
                let Some(prompt) = guard.as_mut() else {
                    return EventResult::Ignored;
                };
                if !dialog_rect.contains(mouse.position) {
                    let id = prompt.id.clone();
                    *guard = None;
                    self.last_action = Some(PromptUiAction::Cancel { id });
                    return EventResult::Consumed;
                }
                if let ActivePromptKind::QuickPick {
                    items,
                    filtered_indices,
                    selected_index,
                    can_pick_many,
                    picked_indices,
                    title,
                    ..
                } = &mut prompt.kind
                {
                    let header_h = if title.as_deref().is_some_and(|s| !s.is_empty()) {
                        font.line_height + 6.0
                    } else {
                        0.0
                    };
                    let list_y = dialog_rect.min_y() + 8.0 + header_h + 30.0 + 6.0;
                    let row_h = (font.line_height + 10.0).max(24.0);
                    if mouse.position.y >= list_y {
                        let vis_pos = ((mouse.position.y - list_y) / row_h).floor().max(0.0) as usize;
                        let vis_idx = (*self.scroll_offset.read()).saturating_add(vis_pos);
                        if let Some(&item_idx) = filtered_indices.get(vis_idx) {
                            if items.get(item_idx).is_some_and(quick_pick_item_is_separator) {
                                return EventResult::Consumed;
                            }
                            *selected_index = vis_idx;
                            if *can_pick_many {
                                if !picked_indices.insert(item_idx) {
                                    picked_indices.remove(&item_idx);
                                }
                            } else if let Some(item) = items.get(item_idx).cloned() {
                                let id = prompt.id.clone();
                                *guard = None;
                                self.last_action = Some(PromptUiAction::SubmitQuickPick {
                                    id,
                                    value: item,
                                });
                            }
                        }
                    }
                }
                EventResult::Consumed
            }
            InputEvent::ScrollWheel(scroll)
                if dialog_rect.contains(scroll.position) && scroll.delta_y.is_finite() =>
            {
                let guard = self.active.read();
                if let Some(prompt) = guard.as_ref() {
                    if let ActivePromptKind::QuickPick {
                        filtered_indices,
                        title,
                        ..
                    } = &prompt.kind
                    {
                        let header_h = if title.as_deref().is_some_and(|s| !s.is_empty()) {
                            font.line_height + 6.0
                        } else {
                            0.0
                        };
                        let list_h =
                            (dialog_rect.height() - (8.0 + header_h + 30.0 + 6.0)).max(24.0);
                        let row_h = (font.line_height + 10.0).max(24.0);
                        let max_visible = (list_h / row_h).floor().max(1.0) as usize;
                        let max_scroll = filtered_indices.len().saturating_sub(max_visible);
                        let step = (scroll.delta_y.abs() / row_h).ceil().max(1.0) as usize;
                        let mut cur = self.scroll_offset.write();
                        *cur = if scroll.delta_y < 0.0 {
                            (*cur + step).min(max_scroll)
                        } else {
                            cur.saturating_sub(step)
                        };
                    }
                }
                EventResult::Consumed
            }
            InputEvent::ImeEnabled => {
                self.ime_enabled = true;
                EventResult::Consumed
            }
            InputEvent::ImeDisabled => {
                self.ime_enabled = false;
                *self.ime_composition.write() = None;
                self.input_state.write().handle_ime_disabled();
                EventResult::Consumed
            }
            InputEvent::ImePreedit { text, cursor } => {
                *self.ime_composition.write() = if text.is_empty() {
                    None
                } else {
                    Some(ImeComposition::new(text.clone(), *cursor))
                };
                self.input_state
                    .write()
                    .handle_ime_preedit(text.clone(), *cursor);
                EventResult::Consumed
            }
            InputEvent::ImeCommit(text) => {
                *self.ime_composition.write() = None;
                if text.is_empty() {
                    self.input_state.write().handle_ime_disabled();
                    return EventResult::Consumed;
                }
                let mut guard = self.active.write();
                let Some(prompt) = guard.as_mut() else {
                    return EventResult::Ignored;
                };
                match &mut prompt.kind {
                    ActivePromptKind::QuickPick {
                        items,
                        filtered_indices,
                        selected_index,
                        filter_query,
                        ..
                    } => {
                        if self.input_state.write().handle_ime_commit(filter_query, text) {
                            let hits = refilter_quick_pick(
                                items,
                                filter_query,
                                filtered_indices,
                                selected_index,
                            );
                            *self.match_indices.write() = hits;
                            *self.scroll_offset.write() = 0;
                        }
                    }
                    ActivePromptKind::InputBox {
                        input_text,
                        has_validate_input,
                        ..
                    } => {
                        if self.input_state.write().handle_ime_commit(input_text, text)
                            && *has_validate_input
                        {
                            self.last_action = Some(PromptUiAction::ValidateInput {
                                id: prompt.id.clone(),
                                client_id: prompt.client_id.clone(),
                                value: input_text.clone(),
                            });
                        }
                    }
                }
                EventResult::Consumed
            }
            _ => EventResult::Consumed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_ext_host::window::NotificationActionItem;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyEvent, MouseButton, MouseEvent};
    use serde_json::json;

    fn make_notif(id: &str, message: &str, modal: bool, items: &[&str]) -> ExtNotificationState {
        ExtNotificationState {
            id: id.to_string(),
            severity: NotificationSeverity::Warning,
            message: message.to_string(),
            detail: if modal {
                Some("Detailed context".to_string())
            } else {
                None
            },
            modal,
            items: items
                .iter()
                .map(|t| NotificationActionItem {
                    title: (*t).to_string(),
                    is_close_affordance: false,
                    raw: json!(*t),
                })
                .collect(),
            selected_action: None,
            dismissed: false,
            resolved: false,
        }
    }

    #[test]
    fn test_notifications_dedup_tiny_viewport_and_modal_dialog() {
        let mut overlay = NotificationsOverlay::new();
        let n1 = make_notif("n1", "UniqueToastOnce", false, &["Reload"]);
        overlay.sync_notifications(&[n1.clone(), n1]);
        assert_eq!(overlay.notifications().len(), 1);

        let tiny = Rect::from_xywh(0.0, 0.0, 240.0, 180.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        overlay.render(tiny, &theme, &font, &mut scene);

        assert_eq!(
            scene
                .glyph_runs()
                .iter()
                .filter(|g| g.text.contains("UniqueToastOnce"))
                .count(),
            1
        );
        for q in scene.quads() {
            assert!(
                q.bounds.width().is_finite()
                    && q.bounds.height().is_finite()
                    && q.bounds.width() >= 0.0
                    && q.bounds.height() >= 0.0
            );
        }

        // Modal notification renders AccessibleRole::Dialog with detail and handles click
        let modal = make_notif("m1", "Overwrite?", true, &["Overwrite"]);
        overlay.sync_notifications(&[modal]);
        let nodes = overlay.accessibility_nodes(tiny, &font);
        assert!(nodes.iter().any(|n| n.role == AccessibleRole::Dialog));

        let mut modal_scene = Scene::new();
        overlay.render(tiny, &theme, &font, &mut modal_scene);
        assert!(modal_scene.contains_text("Overwrite?"));
        assert!(modal_scene.contains_text("Detailed context"));

        let btn_bounds = nodes[0]
            .children
            .iter()
            .find(|c| c.name == "Overwrite")
            .unwrap()
            .bounds;
        let click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(
                btn_bounds.min_x() + btn_bounds.width() * 0.5,
                btn_bounds.min_y() + btn_bounds.height() * 0.5,
            ),
            MouseButton::Left,
        ));
        assert_eq!(overlay.handle_event(&click, tiny), EventResult::Consumed);
        assert_eq!(
            overlay.last_action,
            Some(NotificationUiAction::SelectAction {
                id: "m1".to_string(),
                action_title: "Overwrite".to_string(),
            })
        );
        assert!(overlay.is_empty());
    }

    #[test]
    fn test_prompt_overlay_quickpick_and_inputbox_navigation() {
        let mut overlay = PromptOverlay::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let qp = ExtPromptState {
            id: "p1".to_string(),
            client_id: Some("c1".to_string()),
            kind: ExtPromptKind::QuickPick {
                items: vec![json!({ "label": "Debug" }), json!({ "label": "Release" })],
                can_pick_many: false,
                place_holder: Some("Select profile".to_string()),
                title: None,
                has_on_did_select_item: false,
                options: json!({}),
            },
            response: None,
            resolved: false,
        };
        overlay.sync_prompts(&[qp]);
        assert!(overlay.is_open());

        let mut scene = Scene::new();
        overlay.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Debug"));
        assert!(scene.contains_text("Release"));

        overlay.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        overlay.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            overlay.last_action,
            Some(PromptUiAction::SubmitQuickPick {
                id: "p1".to_string(),
                value: json!({ "label": "Release" }),
            })
        );
        assert!(!overlay.is_open());

        // InputBox typing + Escape cancel
        let ib = ExtPromptState {
            id: "p2".to_string(),
            client_id: None,
            kind: ExtPromptKind::InputBox {
                prompt: Some("Module name".to_string()),
                place_holder: Some("mod".to_string()),
                value: None,
                password: false,
                title: None,
                has_validate_input: false,
                options: json!({}),
            },
            response: None,
            resolved: false,
        };
        overlay.sync_prompts(&[ib]);
        overlay.handle_event(
            &InputEvent::KeyDown(
                KeyEvent::new(KeyCode::Char('a'), Modifiers::none()).with_text("a".to_string()),
            ),
            bounds,
        );
        overlay.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            overlay.last_action,
            Some(PromptUiAction::Cancel {
                id: "p2".to_string(),
            })
        );
        assert!(!overlay.is_open());

        // Tiny viewport (240x180 and 120x80) and stale click safety
        for (w, h) in [(240.0, 180.0), (120.0, 80.0)] {
            let tiny = Rect::from_xywh(0.0, 0.0, w, h);
            let qp_tiny = ExtPromptState {
                id: "p_tiny".to_string(),
                client_id: None,
                kind: ExtPromptKind::QuickPick {
                    items: vec![json!({ "label": "One" }), json!({ "label": "Two" })],
                    can_pick_many: false,
                    place_holder: Some("Filter".to_string()),
                    title: Some("Title".to_string()),
                    has_on_did_select_item: false,
                    options: json!({}),
                },
                response: None,
                resolved: false,
            };
            overlay.sync_prompts(&[qp_tiny]);
            let mut tiny_scene = Scene::new();
            overlay.render(tiny, &theme, &font, &mut tiny_scene);
            for q in tiny_scene.quads() {
                assert!(
                    q.bounds.min_x().is_finite()
                        && q.bounds.min_y().is_finite()
                        && q.bounds.width().is_finite()
                        && q.bounds.height().is_finite()
                        && q.bounds.width() >= 0.0
                        && q.bounds.height() >= 0.0
                        && q.bounds.max_x() <= w + 0.01
                        && q.bounds.max_y() <= h + 0.01
                );
            }
            overlay.sync_prompts(&[]);
        }

        // Stale click after prompt dismissal is a safe no-op
        overlay.last_action = None;
        let stale_click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(50.0, 50.0),
            MouseButton::Left,
        ));
        assert_eq!(overlay.handle_event(&stale_click, bounds), EventResult::Ignored);
        assert!(overlay.last_action.is_none());
    }

    #[test]
    fn test_notification_center_dnd_progress_expand_source_and_clear_all() {
        let mut overlay = NotificationsOverlay::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. Do Not Disturb suppresses Info/Warning toasts but still records them in history,
        //    while allowing Error toasts through.
        overlay.set_do_not_disturb(true);
        overlay.push_builtin_toast_with_source(
            "builtin:info1",
            NotificationSeverity::Info,
            "Indexing crates...",
            Some("Analyzing 42 workspace crates"),
            Some("rust-analyzer"),
            &["Show Output"],
        );
        overlay.set_progress("builtin:info1", Some(0.65));
        overlay.push_builtin_toast_with_source(
            "builtin:err1",
            NotificationSeverity::Error,
            "Build failed",
            Some("exit code 101"),
            Some("cargo"),
            &[],
        );
        assert_eq!(overlay.history_count(), 2);

        let mut toast_scene = Scene::new();
        overlay.render(bounds, &theme, &font, &mut toast_scene);
        assert!(
            !toast_scene.contains_text("Indexing crates..."),
            "DND must suppress non-error transient toasts"
        );
        assert!(
            toast_scene.contains_text("Build failed"),
            "DND must allow Error toasts"
        );
        assert!(toast_scene.contains_text("Source: cargo"));

        // 2. Open persistent Notification Center drawer — both notifications visible, expand detail & progress bar
        overlay.open_center();
        assert!(overlay.is_center_open());
        overlay.toggle_expanded("builtin:info1");
        assert!(overlay.is_expanded("builtin:info1"));
        overlay.advance_progress_pulse(0.4);
        assert!(overlay.progress_pulse_phase() > 0.0);

        let mut center_scene = Scene::new();
        overlay.render(bounds, &theme, &font, &mut center_scene);
        assert!(center_scene.contains_text("NOTIFICATIONS (2)"));
        assert!(center_scene.contains_text("Indexing crates..."));
        assert!(center_scene.contains_text("Analyzing 42 workspace crates"));
        assert!(center_scene.contains_text("Source: rust-analyzer"));

        // 3. Transient auto-dismiss hides toast but keeps notification in persistent history
        overlay.set_do_not_disturb(false);
        overlay.close_center();
        overlay.set_toast_auto_dismiss("builtin:err1", 5000);
        assert_eq!(overlay.tick_toasts(5000), 1);
        assert_eq!(overlay.history_count(), 2);

        // 4. Clear All button in Notification Center removes all history entries
        overlay.open_center();
        let mut center_scene2 = Scene::new();
        overlay.render(bounds, &theme, &font, &mut center_scene2);
        let clear_rect = overlay
            .center_hits
            .read()
            .iter()
            .find_map(|(r, t)| (*t == NotificationHitTarget::CenterClearAll).then_some(*r))
            .expect("Clear All button rect");
        overlay.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(clear_rect.min_x() + 4.0, clear_rect.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(overlay.history_count(), 0);
        assert!(overlay.is_empty());
    }

    #[test]
    fn test_prompt_overlay_nucleo_fuzzy_matching_highlights_and_scrolling() {
        let mut overlay = PromptOverlay::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut items = vec![
            json!({ "label": "Group A", "kind": -1 }),
            json!({ "label": "f_o_r_m_a_t_scattered" }),
            json!({ "label": "Format Document", "description": "Editor action" }),
        ];
        for i in 0..40 {
            items.push(json!({ "label": format!("Extra Option {i}") }));
        }
        overlay.open_builtin_quick_pick(
            "builtin:fuzzyTest",
            Some("Choose Action".into()),
            Some("Filter...".into()),
            items,
        );

        // Initial selection skips separator at index 0
        if let Some(active) = overlay.active_prompt() {
            if let ActivePromptKind::QuickPick { selected_index, .. } = active.kind {
                assert_eq!(selected_index, 1);
            }
        }

        // Type fuzzy query "fdoc" -> matches "Format Document" via nucleo-matcher (not literal substring!)
        for ch in ['f', 'd', 'o', 'c'] {
            overlay.handle_event(
                &InputEvent::KeyDown(
                    KeyEvent::new(KeyCode::Char(ch), Modifiers::none()).with_text(ch.to_string()),
                ),
                bounds,
            );
        }
        let hits = overlay.match_indices();
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].is_empty());

        let mut scene = Scene::new();
        overlay.render(bounds, &theme, &font, &mut scene);
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.bold && r.color == theme.activity_bar_active_border));

        // Pressing Enter submits the fuzzy-matched item
        overlay.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            overlay.last_action,
            Some(PromptUiAction::SubmitQuickPick {
                id: "builtin:fuzzyTest".to_string(),
                value: json!({ "label": "Format Document", "description": "Editor action" }),
            })
        );
    }

    #[test]
    fn test_prompt_overlay_sync_prompts_resets_stale_state_skips_separator_and_ime_commits_at_cursor()
    {
        let mut overlay = PromptOverlay::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);

        // 1. Activate first prompt, filter it, scroll it, and set IME preedit.
        let mut first_items = Vec::new();
        for i in 0..30 {
            first_items.push(json!({ "label": format!("Alpha Item {i}") }));
        }
        let p1 = ExtPromptState {
            id: "ext-p1".to_string(),
            client_id: Some("c1".to_string()),
            kind: ExtPromptKind::QuickPick {
                items: first_items,
                can_pick_many: false,
                place_holder: None,
                title: Some("First".to_string()),
                has_on_did_select_item: false,
                options: json!({}),
            },
            response: None,
            resolved: false,
        };
        overlay.sync_prompts(&[p1]);
        for ch in ['A', 'l', 'p'] {
            overlay.handle_event(
                &InputEvent::KeyDown(
                    KeyEvent::new(KeyCode::Char(ch), Modifiers::none()).with_text(ch.to_string()),
                ),
                bounds,
            );
        }
        *overlay.scroll_offset.write() = 12;
        overlay.handle_event(
            &InputEvent::ImePreedit {
                text: "pre".to_string(),
                cursor: Some((0, 3)),
            },
            bounds,
        );
        assert!(overlay.match_indices().iter().any(|m| !m.is_empty()));
        assert_eq!(overlay.scroll_offset(), 12);

        // 2. Switch to a brand-new ExtPromptState starting with a Separator via sync_prompts.
        let p2 = ExtPromptState {
            id: "ext-p2".to_string(),
            client_id: Some("c1".to_string()),
            kind: ExtPromptKind::QuickPick {
                items: vec![
                    json!({ "label": "Section Header", "kind": -1 }),
                    json!({ "label": "Beta Action" }),
                    json!({ "label": "Gamma Action" }),
                ],
                can_pick_many: false,
                place_holder: None,
                title: Some("Second".to_string()),
                has_on_did_select_item: false,
                options: json!({}),
            },
            response: None,
            resolved: false,
        };
        overlay.sync_prompts(&[p2]);

        // Stale scroll, match_indices, input_state, and IME preedit must all be cleared;
        // selected_index must skip leading separator at index 0.
        assert_eq!(overlay.scroll_offset(), 0);
        assert!(overlay.ime_composition.read().is_none());
        assert_eq!(overlay.match_indices().len(), 3);
        assert!(overlay.match_indices().iter().all(|m| m.is_empty()));
        assert_eq!(overlay.input_state.read().cursor(""), 0);
        match overlay.active_prompt().unwrap().kind {
            ActivePromptKind::QuickPick { selected_index, .. } => assert_eq!(selected_index, 1),
            _ => panic!("expected QuickPick"),
        }

        // 3. open_local_input_box resets input_state and ImeCommit inserts at cursor (not just push_str at end).
        overlay.open_local_input_box(
            "rename",
            Some("Rename".to_string()),
            None,
            None,
            Some("ac".to_string()),
        );
        // Move cursor left by 1 (between 'a' and 'c'), then commit "b" via IME -> "abc".
        overlay.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowLeft, Modifiers::none())),
            bounds,
        );
        overlay.handle_event(&InputEvent::ImeCommit("b".to_string()), bounds);
        match overlay.active_prompt().unwrap().kind {
            ActivePromptKind::InputBox { ref input_text, .. } => assert_eq!(input_text, "abc"),
            _ => panic!("expected InputBox"),
        }
    }

    #[test]
    fn test_toast_and_center_wrap_and_clip_long_messages_before_dismiss_button() {
        use rustcode_platform::render::SceneNode;

        let overlay = NotificationsOverlay::new();
        let long_msg = "'1796553243.txt' is outside the trusted workspace. Do you trust the authors of the files in this folder?";
        overlay.push_builtin_info("builtin:untrustedExternalFilePrompt", long_msg, &[]);

        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let font = FontMetrics::default_ui();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. Non-modal toast wraps to multiple lines, grows vertically, stays left of dismiss [✕], and pushes a clip rect.
        let layouts = overlay.compute_layouts(bounds, &font);
        assert_eq!(layouts.len(), 1);
        let card = &layouts[0];
        let lines: Vec<&str> = card.message.split('\n').collect();
        assert!(
            lines.len() >= 2,
            "expected long toast message to wrap across multiple lines, got: {:?}",
            card.message
        );
        assert!(
            card.message_rect.max_x() <= card.dismiss_rect.min_x(),
            "message_rect ({:?}) must stay left of dismiss_rect ({:?})",
            card.message_rect,
            card.dismiss_rect
        );
        assert!(card.message_rect.height() >= lines.len() as f32 * font.line_height.max(12.0) - 0.1);
        for line in &lines {
            assert!(
                measure_label_width(line, &font, font.font_size) <= card.message_rect.width() + 0.1,
                "wrapped line {line:?} exceeded message_rect width {}",
                card.message_rect.width()
            );
        }

        let mut toast_scene = Scene::new();
        overlay.render(bounds, &theme, &font, &mut toast_scene);
        let mut active_clips: Vec<Rect> = Vec::new();
        let mut saw_message_run = false;
        for node in toast_scene.nodes() {
            match node {
                SceneNode::PushClip(r) => active_clips.push(*r),
                SceneNode::PopClip => {
                    assert!(active_clips.pop().is_some(), "unbalanced PopClip");
                }
                SceneNode::GlyphRun(run) if run.text != "✕" => {
                    saw_message_run = true;
                    let clip = active_clips
                        .last()
                        .expect("toast message text must be rendered inside PushClip");
                    assert!(
                        clip.max_x() <= card.dismiss_rect.min_x(),
                        "toast text clip ({clip:?}) must not cross dismiss_rect ({:?})",
                        card.dismiss_rect
                    );
                }
                _ => {}
            }
        }
        assert!(saw_message_run);
        assert!(active_clips.is_empty(), "unclosed PushClip in toast scene");

        // 2. Notification Center card also wraps and clips before its dismiss button.
        overlay.open_center();
        let mut center_scene = Scene::new();
        overlay.render(bounds, &theme, &font, &mut center_scene);
        let dismiss_x = overlay
            .center_hits
            .read()
            .iter()
            .find_map(|(r, t)| matches!(t, NotificationHitTarget::Dismiss { .. }).then_some(r.min_x()))
            .expect("center dismiss hit target");
        let mut center_clips: Vec<Rect> = Vec::new();
        let mut center_msg_runs = 0usize;
        for node in center_scene.nodes() {
            match node {
                SceneNode::PushClip(r) => center_clips.push(*r),
                SceneNode::PopClip => {
                    assert!(center_clips.pop().is_some(), "unbalanced PopClip in center");
                }
                SceneNode::GlyphRun(run) if run.text.contains("1796553243.txt") || run.text.contains("authors") => {
                    center_msg_runs += 1;
                    let clip = center_clips
                        .last()
                        .expect("center message text must be clipped");
                    assert!(
                        clip.max_x() <= dismiss_x,
                        "center message clip ({clip:?}) must stay left of dismiss x={dismiss_x}"
                    );
                }
                _ => {}
            }
        }
        assert!(center_msg_runs >= 2, "expected wrapped lines in Notification Center");
        assert!(center_clips.is_empty(), "unclosed PushClip in center scene");
    }
}
