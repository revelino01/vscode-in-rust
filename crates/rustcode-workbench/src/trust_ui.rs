//! Workspace Trust Management Editor (`rustcode://trust`) and Restricted Mode UI helpers.

use parking_lot::RwLock;
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, KeyEvent, MouseButton, Point,
    Quad, Rect, Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::trust::{TrustedFolderEntry, WorkspaceTrustService};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustHitTarget {
    GrantWorkspace,
    RevokeWorkspace,
    FolderInput,
    AddFolder,
    RemoveFolder(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustManagerAction {
    GrantWorkspace,
    RevokeWorkspace,
    AddFolder(String),
    RemoveFolder(String),
}

/// Visual Manage Workspace Trust editor tab (`workbench.trust.manage`, URI `rustcode://trust`).
pub struct TrustManagerView {
    pub trust_service: WorkspaceTrustService,
    pub workspace_folders: Vec<String>,
    pub folder_input: String,
    pub input_focused: bool,
    pub scroll_top: f32,
    pub last_action: Option<TrustManagerAction>,
    pub hit_targets: RwLock<Vec<(Rect, TrustHitTarget)>>,
}

impl Default for TrustManagerView {
    fn default() -> Self {
        Self::new(WorkspaceTrustService::in_memory())
    }
}

impl TrustManagerView {
    pub fn new(trust_service: WorkspaceTrustService) -> Self {
        Self {
            workspace_folders: trust_service.active_folders(),
            trust_service,
            folder_input: String::new(),
            input_focused: false,
            scroll_top: 0.0,
            last_action: None,
            hit_targets: RwLock::new(Vec::new()),
        }
    }

    pub fn sync_from_service(&mut self, trust_service: WorkspaceTrustService, folders: Vec<String>) {
        self.workspace_folders = folders;
        self.trust_service = trust_service;
    }

    pub fn is_trusted(&self) -> bool {
        self.trust_service.is_workspace_trusted()
    }

    pub fn trusted_entries(&self) -> Vec<TrustedFolderEntry> {
        self.trust_service.trusted_folders()
    }

    pub fn take_last_action(&mut self) -> Option<TrustManagerAction> {
        self.last_action.take()
    }

    fn commit_input_folder(&mut self) -> bool {
        let trimmed = self.folder_input.trim().to_string();
        if trimmed.is_empty() {
            return false;
        }
        if self.trust_service.trust_folder(&trimmed).is_ok() {
            self.folder_input.clear();
            self.last_action = Some(TrustManagerAction::AddFolder(trimmed));
            true
        } else {
            false
        }
    }

    fn key_to_char(key: &KeyEvent) -> Option<char> {
        if key.modifiers.ctrl || key.modifiers.alt || key.modifiers.meta {
            return None;
        }
        if let Some(text) = &key.text {
            let mut chars = text.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                if !c.is_control() {
                    return Some(c);
                }
            }
        }
        match key.key {
            KeyCode::Space => Some(' '),
            KeyCode::Char(c) => {
                if key.modifiers.shift {
                    c.to_uppercase().next()
                } else {
                    Some(c)
                }
            }
            _ => None,
        }
    }
}

impl View for TrustManagerView {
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
        scene.push_clip(bounds);
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        let pad_x = 24.0;
        let x = bounds.min_x() + pad_x;
        let max_w = (bounds.width() - pad_x * 2.0).max(120.0);
        let mut y = bounds.min_y() + 20.0 - self.scroll_top.max(0.0);

        // Header
        scene.push_finite_text(
            GlyphRun::new(
                "Workspace Trust".to_string(),
                Point::new(x, y),
                Rect::from_xywh(x, y, max_w, font.line_height * 1.4),
                theme.editor_foreground,
                font.font_size * 1.35,
            ).with_font_metrics(font)
            .with_style(true, false, false),
        );
        y += font.line_height * 1.7;

        let is_trusted = self.trust_service.is_workspace_trusted();
        let status_label = if is_trusted {
            "Current Workspace Status: Trusted"
        } else {
            "Current Workspace Status: Restricted Mode (Untrusted)"
        };
        let status_color = if is_trusted {
            theme.editor_foreground
        } else {
            theme.editor_warning_foreground
        };
        scene.push_finite_text(GlyphRun::new(
            status_label.to_string(),
            Point::new(x, y),
            Rect::from_xywh(x, y, max_w, font.line_height),
            status_color,
            font.font_size,
        ).with_font_metrics(font));
        y += font.line_height + 6.0;

        let ws_summary = if self.workspace_folders.is_empty() {
            "Folders: (Empty Window)".to_string()
        } else {
            format!("Folders: {}", self.workspace_folders.join(", "))
        };
        scene.push_finite_text(GlyphRun::new(
            ws_summary,
            Point::new(x, y),
            Rect::from_xywh(x, y, max_w, font.line_height),
            theme.tab_inactive_fg,
            font.font_size * 0.9,
        ).with_font_metrics(font));
        y += font.line_height + 12.0;

        // Primary Trust / Don't Trust buttons
        let btn_h = 26.0;
        let trust_w = (font.text_width("Trust") + 24.0).max(86.0);
        let trust_rect = Rect::from_xywh(x, y, trust_w, btn_h);
        scene.push_finite_quad(
            Quad::new(trust_rect)
                .with_background(theme.command_palette_selected_bg)
                .with_corner_radius(3.0),
        );
        scene.push_finite_text(GlyphRun::new(
            "Trust".to_string(),
            Point::new(trust_rect.min_x() + 12.0, trust_rect.min_y() + 5.0),
            trust_rect,
            theme.activity_bar_fg,
            font.font_size * 0.9,
        ).with_font_metrics(font));
        targets.push((trust_rect, TrustHitTarget::GrantWorkspace));

        let revoke_w = (font.text_width("Don't Trust") + 24.0).max(110.0);
        let revoke_rect = Rect::from_xywh(trust_rect.max_x() + 10.0, y, revoke_w, btn_h);
        scene.push_finite_quad(
            Quad::new(revoke_rect)
                .with_background(theme.panel_bg)
                .with_border(theme.panel_border, 1.0)
                .with_corner_radius(3.0),
        );
        scene.push_finite_text(GlyphRun::new(
            "Don't Trust".to_string(),
            Point::new(revoke_rect.min_x() + 12.0, revoke_rect.min_y() + 5.0),
            revoke_rect,
            theme.editor_foreground,
            font.font_size * 0.9,
        ).with_font_metrics(font));
        targets.push((revoke_rect, TrustHitTarget::RevokeWorkspace));
        y += btn_h + 18.0;

        // Description of Restricted Mode protections
        for line in [
            "Restricted Mode protects against automatic code execution:",
            "• Restricted workspace settings (shells, interpreters, server paths) are ignored.",
            "• Tasks (tasks.json & folderOpen auto-run) and launch.json debugging are disabled.",
            "• Extensions without untrustedWorkspaces support are paused until trust is granted.",
        ] {
            scene.push_finite_text(GlyphRun::new(
                line.to_string(),
                Point::new(x, y),
                Rect::from_xywh(x, y, max_w, font.line_height),
                theme.tab_inactive_fg,
                font.font_size * 0.88,
            ).with_font_metrics(font));
            y += font.line_height + 3.0;
        }
        y += 14.0;

        // Add Folder input row
        scene.push_finite_text(
            GlyphRun::new(
                "Trusted Folders & Hosts".to_string(),
                Point::new(x, y),
                Rect::from_xywh(x, y, max_w, font.line_height),
                theme.editor_foreground,
                font.font_size * 1.05,
            ).with_font_metrics(font)
            .with_style(true, false, false),
        );
        y += font.line_height + 8.0;

        let add_btn_w = (font.text_width("Add Folder") + 20.0).max(96.0);
        let input_w = (max_w - add_btn_w - 8.0).max(80.0);
        let input_rect = Rect::from_xywh(x, y, input_w, 26.0);
        let add_rect = Rect::from_xywh(input_rect.max_x() + 8.0, y, add_btn_w, 26.0);

        scene.push_finite_quad(
            Quad::new(input_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(
                    if self.input_focused {
                        theme.activity_bar_active_border
                    } else {
                        theme.panel_border
                    },
                    Edges::all(1.0),
                )
                .with_corner_radius(2.0),
        );
        let input_display = if self.folder_input.is_empty() {
            "Enter folder path or vscode-remote:// URI..."
        } else {
            self.folder_input.as_str()
        };
        scene.push_finite_text(GlyphRun::new(
            input_display.to_string(),
            Point::new(input_rect.min_x() + 8.0, input_rect.min_y() + 5.0),
            input_rect,
            if self.folder_input.is_empty() {
                theme.tab_inactive_fg
            } else {
                theme.editor_foreground
            },
            font.font_size * 0.88,
        ).with_font_metrics(font));
        targets.push((input_rect, TrustHitTarget::FolderInput));

        scene.push_finite_quad(
            Quad::new(add_rect)
                .with_background(theme.panel_bg)
                .with_border(theme.panel_border, 1.0)
                .with_corner_radius(3.0),
        );
        scene.push_finite_text(GlyphRun::new(
            "Add Folder".to_string(),
            Point::new(add_rect.min_x() + 10.0, add_rect.min_y() + 5.0),
            add_rect,
            theme.editor_foreground,
            font.font_size * 0.88,
        ).with_font_metrics(font));
        targets.push((add_rect, TrustHitTarget::AddFolder));
        y += 34.0;

        // Listed trusted folders with Remove button
        let entries = self.trust_service.trusted_folders();
        if entries.is_empty() {
            scene.push_finite_text(GlyphRun::new(
                "No trusted folders configured yet.".to_string(),
                Point::new(x, y),
                Rect::from_xywh(x, y, max_w, font.line_height),
                theme.tab_inactive_fg,
                font.font_size * 0.88,
            ).with_font_metrics(font));
        } else {
            let row_h = 26.0;
            let rem_w = (font.text_width("Remove") + 16.0).max(70.0);
            for entry in entries {
                if y + row_h > bounds.max_y() {
                    break;
                }
                let row_rect = Rect::from_xywh(x, y, max_w, row_h);
                scene.push_finite_quad(
                    Quad::new(row_rect)
                        .with_background(theme.panel_bg)
                        .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
                );
                let label_rect = Rect::from_xywh(x + 8.0, y + 4.0, (max_w - rem_w - 16.0).max(40.0), font.line_height);
                scene.push_finite_text(GlyphRun::new(
                    entry.uri.clone(),
                    Point::new(label_rect.min_x(), label_rect.min_y()),
                    label_rect,
                    theme.editor_foreground,
                    font.font_size * 0.88,
                ).with_font_metrics(font));
                let rem_rect = Rect::from_xywh(row_rect.max_x() - rem_w - 4.0, y + 3.0, rem_w, 20.0);
                scene.push_finite_quad(
                    Quad::new(rem_rect)
                        .with_background(theme.editor_background)
                        .with_border(theme.panel_border, 1.0)
                        .with_corner_radius(2.0),
                );
                scene.push_finite_text(GlyphRun::new(
                    "Remove".to_string(),
                    Point::new(rem_rect.min_x() + 8.0, rem_rect.min_y() + 2.0),
                    rem_rect,
                    theme.editor_foreground,
                    font.font_size * 0.82,
                ).with_font_metrics(font));
                targets.push((rem_rect, TrustHitTarget::RemoveFolder(entry.uri)));
                y += row_h + 2.0;
            }
        }

        scene.pop_clip();
        *self.hit_targets.write() = targets;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::MouseDown(mouse) => {
                if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let targets = self.hit_targets.read().clone();
                for (rect, target) in targets.into_iter().rev() {
                    if rect.contains(mouse.position) {
                        match target {
                            TrustHitTarget::GrantWorkspace => {
                                self.input_focused = false;
                                let _ = self.trust_service.grant_active_workspace_trust();
                                self.last_action = Some(TrustManagerAction::GrantWorkspace);
                                return EventResult::Consumed;
                            }
                            TrustHitTarget::RevokeWorkspace => {
                                self.input_focused = false;
                                let _ = self.trust_service.revoke_active_workspace_trust();
                                self.last_action = Some(TrustManagerAction::RevokeWorkspace);
                                return EventResult::Consumed;
                            }
                            TrustHitTarget::FolderInput => {
                                self.input_focused = true;
                                return EventResult::Consumed;
                            }
                            TrustHitTarget::AddFolder => {
                                self.input_focused = false;
                                self.commit_input_folder();
                                return EventResult::Consumed;
                            }
                            TrustHitTarget::RemoveFolder(uri) => {
                                self.input_focused = false;
                                let _ = self.trust_service.remove_trusted_folder(&uri);
                                self.last_action = Some(TrustManagerAction::RemoveFolder(uri));
                                return EventResult::Consumed;
                            }
                        }
                    }
                }
                self.input_focused = false;
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) if self.input_focused => match key.key {
                KeyCode::Enter => {
                    self.commit_input_folder();
                    EventResult::Consumed
                }
                KeyCode::Backspace => {
                    self.folder_input.pop();
                    EventResult::Consumed
                }
                KeyCode::Escape => {
                    self.input_focused = false;
                    EventResult::Consumed
                }
                _ => {
                    if let Some(ch) = Self::key_to_char(key) {
                        self.folder_input.push(ch);
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    }
                }
            },
            InputEvent::ScrollWheel(scroll) => {
                if !bounds.contains(scroll.position) || !scroll.delta_y.is_finite() {
                    return EventResult::Ignored;
                }
                self.scroll_top = (self.scroll_top + scroll.delta_y).max(0.0);
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::MouseEvent;

    #[test]
    fn test_trust_manager_view_add_grant_revoke_and_remove_folder() {
        let svc = WorkspaceTrustService::in_memory();
        svc.set_active_workspace(["/tmp/untrusted-proj"]);
        let mut view = TrustManagerView::new(svc.clone());
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);
        let theme = WorkbenchThemeStyles::default();
        let font = FontMetrics::default_monospace();

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Workspace Trust"));
        assert!(scene.contains_text("Restricted Mode (Untrusted)"));

        // Click "Trust"
        let trust_rect = view
            .hit_targets
            .read()
            .iter()
            .find_map(|(r, t)| matches!(t, TrustHitTarget::GrantWorkspace).then_some(*r))
            .unwrap();
        let click = |pos: Point| {
            InputEvent::MouseDown(MouseEvent {
                position: pos,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
            })
        };
        assert_eq!(
            view.handle_event(&click(Point::new(trust_rect.min_x() + 5.0, trust_rect.min_y() + 5.0)), bounds),
            EventResult::Consumed
        );
        assert_eq!(view.take_last_action(), Some(TrustManagerAction::GrantWorkspace));
        assert!(svc.is_workspace_trusted());

        // Add another folder via FolderInput + AddFolder
        view.folder_input = "/tmp/other-trusted".to_string();
        let mut scene2 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene2);
        let add_rect = view
            .hit_targets
            .read()
            .iter()
            .find_map(|(r, t)| matches!(t, TrustHitTarget::AddFolder).then_some(*r))
            .unwrap();
        assert_eq!(
            view.handle_event(&click(Point::new(add_rect.min_x() + 5.0, add_rect.min_y() + 5.0)), bounds),
            EventResult::Consumed
        );
        assert!(svc.is_folder_trusted("/tmp/other-trusted"));

        // Render shows trusted entry with Remove button -> click Remove
        let mut scene3 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene3);
        let rem_rect = view
            .hit_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                TrustHitTarget::RemoveFolder(u) if u.contains("other-trusted") => Some(*r),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            view.handle_event(&click(Point::new(rem_rect.min_x() + 5.0, rem_rect.min_y() + 5.0)), bounds),
            EventResult::Consumed
        );
        assert!(!svc.is_folder_trusted("/tmp/other-trusted"));
    }
}
