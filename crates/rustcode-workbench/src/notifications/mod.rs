//! Notification toasts, modal message dialogs, and interactive QuickPick / InputBox prompt UI.

use parking_lot::RwLock;
use rustcode_ext_host::window::{
    ExtNotificationState, ExtProgressState, ExtPromptKind, ExtPromptState, ExtQuickInputState,
    NotificationSeverity,
};
use rustcode_platform::accessibility::{AccessibleLive, AccessibleNode, AccessibleRole};
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, render_ime_preedit, EventResult, FontMetrics,
    GlyphRun, ImeComposition, InputEvent, KeyCode, KeyEvent, Point, Quad, Rect, Rgba, Scene, Shadow, View,
    WorkbenchThemeStyles,
};
use serde_json::Value;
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
fn wrap_lines(text: &str, width: f32, font: &FontMetrics, size: f32) -> String {
    let fits = |line: &str| font.text_width_sized(line, size) <= width;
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
            // A word wider than the dialog, such as a long file name, breaks anywhere.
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationUiAction {
    SelectAction { id: String, action_title: String },
    Dismiss { id: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NotificationHitTarget {
    Action { id: String, title: String },
    Dismiss { id: String },
    Checkbox { id: String },
    Backdrop,
}

#[derive(Debug, Clone)]
struct NotificationCardLayout {
    id: String,
    severity: NotificationSeverity,
    message: String,
    detail: Option<String>,
    modal: bool,
    card_rect: Rect,
    message_rect: Rect,
    detail_rect: Option<Rect>,
    dismiss_rect: Rect,
    action_buttons: Vec<(String, Rect)>,
    sublabels: Vec<String>,
    /// Row, label and state of the dialog's checkbox.
    checkbox: Option<(Rect, String, bool)>,
}

/// Renders non-blocking notification toast stack and modal notification dialogs.
pub struct NotificationsOverlay {
    notifications: RwLock<Vec<ExtNotificationState>>,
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
            last_action: None,
            last_font: RwLock::new(FontMetrics::default_monospace()),
            focused_button: RwLock::new((String::new(), 0)),
            dialog_extras: RwLock::new(HashMap::new()),
        }
    }

    /// Synchronize active notifications from `ExtHostWindowManager`, deduplicating by ID
    /// and removing any notifications resolved or dismissed externally.
    pub fn sync_notifications(&self, active: &[ExtNotificationState]) {
        let mut seen = HashSet::with_capacity(active.len());
        let mut deduped = Vec::with_capacity(active.len());
        for notif in active {
            if !notif.dismissed && !notif.resolved && seen.insert(notif.id.clone()) {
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
            guard.push(ExtNotificationState {
                id: format!("progress:{}", prog.id),
                severity: NotificationSeverity::Info,
                message: title.to_string(),
                detail,
                modal: false,
                items,
                selected_action: None,
                dismissed: false,
                resolved: false,
            });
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
        let mut guard = self.notifications.write();
        guard.retain(|n| n.id != id);
        guard.push(ExtNotificationState {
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
        });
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

        // Non-modal toast stack from bottom-right upward
        let margin_r = 10.0f32.min((bounds.width() * 0.05).max(2.0));
        let margin_b = if bounds.height() > 80.0 { 28.0 } else { 4.0 };
        let toast_w = (360.0f32)
            .min((bounds.width() - margin_r * 2.0).max(0.0))
            .max(bounds.width().min(120.0));
        let toast_x = (bounds.max_x() - toast_w - margin_r).max(bounds.min_x());
        let mut cursor_bottom = (bounds.max_y() - margin_b).max(bounds.min_y());

        for notif in list.iter().filter(|n| !n.modal).rev() {
            let has_buttons = !notif.items.is_empty();
            let raw_h = pad + line_h + if has_buttons { 8.0 + btn_h } else { 0.0 } + pad;
            let toast_h = raw_h.min((cursor_bottom - bounds.min_y()).max(0.0));
            if toast_h <= 2.0 {
                break;
            }
            let toast_y = (cursor_bottom - toast_h).max(bounds.min_y());
            let card_rect = Rect::from_xywh(toast_x, toast_y, toast_w, toast_h).clamp_to_bounds(bounds);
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

            let msg_x = (card_rect.min_x() + pad).min(dismiss_rect.min_x());
            let msg_w = (dismiss_rect.min_x() - msg_x - 4.0).max(0.0);
            let msg_rect = Rect::from_xywh(
                msg_x,
                card_rect.min_y() + pad.min(card_rect.height() * 0.25),
                msg_w,
                line_h.min(card_rect.height()),
            )
            .clamp_to_bounds(card_rect);

            let mut action_buttons = Vec::new();
            if has_buttons {
                let btn_y = (card_rect.max_y() - pad.min(6.0) - btn_h).max(msg_rect.max_y() + 2.0);
                let actual_btn_h = btn_h.min((card_rect.max_y() - btn_y).max(0.0));
                if actual_btn_h > 0.0 {
                    let mut cur_bx = card_rect.min_x() + pad.min(card_rect.width() * 0.1);
                    for item in &notif.items {
                        let bw = (measure_label_width(&item.title, font, font.font_size * 0.9) + 14.0)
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
            }

            layouts.push(NotificationCardLayout {
                sublabels: Vec::new(),
                checkbox: None,
                id: notif.id.clone(),
                severity: notif.severity,
                message: truncate_utf8_chars(&notif.message, 200),
                detail: notif.detail.as_ref().map(|d| truncate_utf8_chars(d, 200)),
                modal: false,
                card_rect,
                message_rect: msg_rect,
                detail_rect: None,
                dismiss_rect,
                action_buttons,
            });

            cursor_bottom = (card_rect.min_y() - 8.0).max(bounds.min_y());
        }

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
                modal: true,
                card_rect,
                message_rect: msg_rect,
                detail_rect,
                dismiss_rect,
                action_buttons,
            });
        }

        layouts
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
            if card.dismiss_rect.width() > 0.0 && card.dismiss_rect.contains(pos) {
                return Some(NotificationHitTarget::Dismiss {
                    id: card.id.clone(),
                });
            }
        }
        if has_modal {
            Some(NotificationHitTarget::Backdrop)
        } else {
            None
        }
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
        let layouts = self.compute_layouts(bounds, font);
        if layouts.is_empty() {
            return;
        }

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
                let _ = push_label_glyph_runs(
                    scene,
                    &card.message,
                    card.message_rect.origin,
                    card.message_rect,
                    font,
                    font.font_size,
                    theme.widgets.notification_fg,
                    false,
                    false,
                    false,
                );
            }

            // Modal detail
            if let (Some(detail), Some(d_rect), false) =
                (&card.detail, card.detail_rect, card.modal)
            {
                if d_rect.width() > 0.0 && d_rect.height() > 0.0 {
                    let _ = push_label_glyph_runs(
                        scene,
                        detail,
                        d_rect.origin,
                        d_rect,
                        font,
                        font.font_size * 0.9,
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
                    NotificationHitTarget::Checkbox { id } => {
                        self.toggle_checkbox(&id);
                        EventResult::Consumed
                    }
                    NotificationHitTarget::Backdrop => EventResult::Consumed,
                }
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
                ActivePromptKind::QuickPick {
                    items: items.clone(),
                    filtered_indices,
                    selected_index: 0,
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

fn refilter_quick_pick(
    items: &[Value],
    query: &str,
    filtered_indices: &mut Vec<usize>,
    selected_index: &mut usize,
) {
    let q = query.trim().to_ascii_lowercase();
    filtered_indices.clear();
    for (idx, item) in items.iter().enumerate() {
        if q.is_empty() {
            filtered_indices.push(idx);
            continue;
        }
        let label = quick_pick_item_label(item).to_ascii_lowercase();
        let desc = quick_pick_item_description(item)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if label.contains(&q) || desc.contains(&q) {
            filtered_indices.push(idx);
        }
    }
    if filtered_indices.is_empty() || *selected_index >= filtered_indices.len() {
        *selected_index = 0;
    }
}

/// Interactive overlay for `vscode.window.showQuickPick` and `vscode.window.showInputBox`.
pub struct PromptOverlay {
    active: Arc<RwLock<Option<ActivePromptUi>>>,
    pub last_action: Option<PromptUiAction>,
    last_font: RwLock<FontMetrics>,
    pub ime_composition: RwLock<Option<ImeComposition>>,
    pub ime_enabled: bool,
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
        *self.ime_composition.write() = None;
        *self.active.write() = Some(ActivePromptUi {
            id: id.to_string(),
            client_id: None,
            kind: ActivePromptKind::QuickPick {
                items,
                filtered_indices,
                selected_index: 0,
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
                *guard = None;
            }
            Some(ext) => {
                let same_id = guard.as_ref().is_some_and(|cur| cur.id == ext.id);
                if !same_id {
                    *guard = Some(ActivePromptUi::from_ext(ext));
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
                                refilter_quick_pick(
                                    items,
                                    filter_query,
                                    filtered_indices,
                                    selected_index,
                                );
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
                    let kind = if is_quick_pick {
                        let mut filtered_indices = Vec::new();
                        let mut selected_index = 0;
                        refilter_quick_pick(
                            &qi_items,
                            &value,
                            &mut filtered_indices,
                            &mut selected_index,
                        );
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
        let mut guard = self.active.write();
        *guard = Some(ActivePromptUi {
            id,
            client_id: None,
            kind: ActivePromptKind::QuickPick {
                items,
                filtered_indices,
                selected_index: 0,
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
        let mut guard = self.active.write();
        *guard = Some(ActivePromptUi {
            id,
            client_id: None,
            kind: ActivePromptKind::InputBox {
                prompt,
                place_holder,
                input_text: value.unwrap_or_default(),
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
                let row_h = (font.line_height + 10.0).max(24.0);
                for (vis_idx, &item_idx) in filtered_indices.iter().enumerate() {
                    let row_y = list_y + vis_idx as f32 * row_h;
                    if row_y >= dialog_rect.max_y() {
                        break;
                    }
                    let row_rect = Rect::from_xywh(
                        dialog_rect.min_x() + 6.0,
                        row_y,
                        (dialog_rect.width() - 12.0).max(0.0),
                        row_h.min((dialog_rect.max_y() - row_y).max(0.0)),
                    )
                    .clamp_to_bounds(dialog_rect);
                    if row_rect.height() <= 0.0 || row_rect.width() <= 0.0 {
                        break;
                    }
                    let is_sel = vis_idx == *selected_index;
                    if is_sel {
                        scene.push_finite_quad(
                            Quad::new(row_rect)
                                .with_background(theme.command_palette_selected_bg)
                                .with_corner_radius(3.0),
                        );
                    }
                    if let Some(item) = items.get(item_idx) {
                        let label = quick_pick_item_label(item);
                        let desc = item
                            .get("description")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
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
                        let _ = push_label_glyph_runs(
                            scene,
                            &text,
                            Point::new(tx, ty),
                            tr,
                            font,
                            font.font_size,
                            theme.command_palette_fg,
                            false,
                            false,
                            false,
                        );
                    }
                }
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
                        has_on_did_select_item,
                        ..
                    } => match &key.key {
                        KeyCode::ArrowDown => {
                            if !filtered_indices.is_empty() {
                                *selected_index = (*selected_index + 1) % filtered_indices.len();
                                if *has_on_did_select_item {
                                    if let Some(item) =
                                        filtered_indices.get(*selected_index).and_then(|&i| items.get(i))
                                    {
                                        self.last_action = Some(PromptUiAction::SelectQuickPickItem {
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
                                if *selected_index == 0 {
                                    *selected_index = filtered_indices.len() - 1;
                                } else {
                                    *selected_index -= 1;
                                }
                                if *has_on_did_select_item {
                                    if let Some(item) =
                                        filtered_indices.get(*selected_index).and_then(|&i| items.get(i))
                                    {
                                        self.last_action = Some(PromptUiAction::SelectQuickPickItem {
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
                                if !picked_indices.insert(item_idx) {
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
                                        .map(|item| Value::Array(vec![item.clone()]))
                                } else {
                                    Some(Value::Array(selected))
                                }
                            } else {
                                filtered_indices
                                    .get(*selected_index)
                                    .and_then(|&idx| items.get(idx))
                                    .cloned()
                            };
                            if let Some(value) = response_opt {
                                let id = prompt.id.clone();
                                *guard = None;
                                self.last_action = Some(PromptUiAction::SubmitQuickPick { id, value });
                            }
                            EventResult::Consumed
                        }
                        KeyCode::Backspace => {
                            if !filter_query.is_empty() {
                                filter_query.pop();
                                refilter_quick_pick(
                                    items,
                                    filter_query,
                                    filtered_indices,
                                    selected_index,
                                );
                                if prompt.id.starts_with("qi:") {
                                    self.last_action = Some(PromptUiAction::QuickInputValueChanged {
                                        id: prompt.id.clone(),
                                        value: filter_query.clone(),
                                    });
                                }
                            }
                            EventResult::Consumed
                        }
                        KeyCode::Space if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta => {
                            filter_query.push(' ');
                            refilter_quick_pick(
                                items,
                                filter_query,
                                filtered_indices,
                                selected_index,
                            );
                            if prompt.id.starts_with("qi:") {
                                self.last_action = Some(PromptUiAction::QuickInputValueChanged {
                                    id: prompt.id.clone(),
                                    value: filter_query.clone(),
                                });
                            }
                            EventResult::Consumed
                        }
                        KeyCode::Char(c) if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta => {
                            match &key.text {
                                Some(txt) if !txt.is_empty() => filter_query.push_str(txt),
                                _ => {
                                    let ch = if key.modifiers.shift {
                                        c.to_ascii_uppercase()
                                    } else {
                                        *c
                                    };
                                    filter_query.push(ch);
                                }
                            }
                            refilter_quick_pick(
                                items,
                                filter_query,
                                filtered_indices,
                                selected_index,
                            );
                            if prompt.id.starts_with("qi:") {
                                self.last_action = Some(PromptUiAction::QuickInputValueChanged {
                                    id: prompt.id.clone(),
                                    value: filter_query.clone(),
                                });
                            }
                            EventResult::Consumed
                        }
                        _ => EventResult::Consumed,
                    },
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
                        KeyCode::Backspace => {
                            input_text.pop();
                            if prompt.id.starts_with("qi:") {
                                self.last_action = Some(PromptUiAction::QuickInputValueChanged {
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
                            EventResult::Consumed
                        }
                        KeyCode::Space if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta => {
                            input_text.push(' ');
                            if prompt.id.starts_with("qi:") {
                                self.last_action = Some(PromptUiAction::QuickInputValueChanged {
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
                            EventResult::Consumed
                        }
                        KeyCode::Char(c) if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta => {
                            match &key.text {
                                Some(txt) if !txt.is_empty() => input_text.push_str(txt),
                                _ => {
                                    let ch = if key.modifiers.shift {
                                        c.to_ascii_uppercase()
                                    } else {
                                        *c
                                    };
                                    input_text.push(ch);
                                }
                            }
                            if prompt.id.starts_with("qi:") {
                                self.last_action = Some(PromptUiAction::QuickInputValueChanged {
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
                            EventResult::Consumed
                        }
                        _ => EventResult::Consumed,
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
                        let vis_idx = ((mouse.position.y - list_y) / row_h).floor().max(0.0) as usize;
                        if let Some(&item_idx) = filtered_indices.get(vis_idx) {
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
            InputEvent::ImeEnabled => {
                self.ime_enabled = true;
                EventResult::Consumed
            }
            InputEvent::ImeDisabled => {
                self.ime_enabled = false;
                *self.ime_composition.write() = None;
                EventResult::Consumed
            }
            InputEvent::ImePreedit { text, cursor } => {
                *self.ime_composition.write() = if text.is_empty() {
                    None
                } else {
                    Some(ImeComposition::new(text.clone(), *cursor))
                };
                EventResult::Consumed
            }
            InputEvent::ImeCommit(text) => {
                *self.ime_composition.write() = None;
                if text.is_empty() {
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
                        filter_query.push_str(text);
                        refilter_quick_pick(items, filter_query, filtered_indices, selected_index);
                    }
                    ActivePromptKind::InputBox {
                        input_text,
                        has_validate_input,
                        ..
                    } => {
                        input_text.push_str(text);
                        if *has_validate_input {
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
}
