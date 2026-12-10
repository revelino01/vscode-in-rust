//! Live wiring for hardened Webviews, Z-order occlusion (`OverlayOcclusionCoordinator`),
//! theme/font CSS custom-property refresh, `WebviewStatePersistenceStore` persistence &
//! serializer restoration, built-in `SimpleBrowserView`, and read-only `PdfPreviewView`.

use super::{PendingLocalPrompt, WorkbenchWindow};
use crate::webview::{
    is_pdf_path, is_simple_browser_uri, OverlayKind, PdfPreviewView, SimpleBrowserAction,
    SimpleBrowserView, SIMPLE_BROWSER_URI_PREFIX,
};
use crate::workbench_view::FocusedRegion;
use rustcode_ext_host::webview::{
    SerializedWebviewPanel, WebviewLifecycleEvent, WebviewStatePersistenceStore,
};
use rustcode_platform::render::Rect;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct WebviewWiringState {
    pub persistence_path: Option<PathBuf>,
    /// Restored webview panels waiting for their extension `WebviewPanelSerializer` to register.
    pending_deserialize: Vec<SerializedWebviewPanel>,
    next_simple_browser_seq: u64,
    next_pdf_seq: u64,
}

impl WorkbenchWindow {
    /// Configure the file path used to persist/restore `WebviewStatePersistenceStore`.
    pub fn set_webview_state_path(&mut self, path: Option<PathBuf>) {
        self.webview_wiring.persistence_path = path;
    }

    /// Persist all active extension webview panel states to the configured store file.
    pub fn save_webview_states(&self) -> Result<usize, String> {
        let Some(path) = self.webview_wiring.persistence_path.as_ref() else {
            return Ok(0);
        };
        let Some(bridge) = &self.language_bridge else {
            return Ok(0);
        };
        let store = bridge.webview_manager.export_persistence_store();
        let count = store.panels.len();
        store.save_to_file(path)?;
        Ok(count)
    }

    /// Restore persisted extension webview panel states from `persistence_path` and trigger
    /// `request_deserialize_webview_panel` for any serializer already registered (queuing the
    /// rest until `WebviewLifecycleEvent::SerializerRegistered` arrives).
    pub fn restore_webview_states(&mut self) -> Result<usize, String> {
        let Some(path) = self.webview_wiring.persistence_path.clone() else {
            return Ok(0);
        };
        if !path.is_file() {
            return Ok(0);
        }
        let Some(bridge) = self.language_bridge.as_ref().map(Arc::clone) else {
            return Ok(0);
        };
        let store = WebviewStatePersistenceStore::load_from_file(&path)?;
        let restored = bridge.webview_manager.restore_from_persistence_store(&store);
        let count = restored.len();
        for panel in restored {
            if bridge.webview_manager.has_panel_serializer(&panel.view_type) {
                self.spawn_deserialize_webview_panel(&bridge, &panel);
            } else {
                self.webview_wiring.pending_deserialize.push(panel);
            }
        }
        self.sync_webviews();
        Ok(count)
    }

    /// Number of restored webview panels still waiting on a serializer registration.
    pub fn pending_deserialized_webview_count(&self) -> usize {
        self.webview_wiring.pending_deserialize.len()
    }

    fn spawn_deserialize_webview_panel(
        &self,
        bridge: &Arc<rustcode_ext_host::provider::LanguageFeatureBridge>,
        panel: &SerializedWebviewPanel,
    ) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let b = Arc::clone(bridge);
        let view_type = panel.view_type.clone();
        let panel_id = panel.id.clone();
        let title = panel.title.clone();
        let state = panel.state.clone();
        handle.spawn(async move {
            let _ = b
                .request_deserialize_webview_panel(&view_type, &panel_id, &title, &state)
                .await;
        });
    }

    /// Drain `ExtHostWebviewManager::take_lifecycle_events()` so newly registered serializers
    /// immediately deserialize restored panels.
    pub(super) fn drain_webview_lifecycle_events(
        &mut self,
        bridge: &Arc<rustcode_ext_host::provider::LanguageFeatureBridge>,
    ) {
        let events = bridge.webview_manager.take_lifecycle_events();
        for ev in events {
            match ev {
                WebviewLifecycleEvent::SerializerRegistered { view_type } => {
                    let mut ready = Vec::new();
                    self.webview_wiring.pending_deserialize.retain(|panel| {
                        if panel.view_type == view_type {
                            ready.push(panel.clone());
                            false
                        } else {
                            true
                        }
                    });
                    for panel in ready {
                        self.spawn_deserialize_webview_panel(bridge, &panel);
                    }
                }
                WebviewLifecycleEvent::SerializerUnregistered { .. }
                | WebviewLifecycleEvent::StateUpdated { .. }
                | WebviewLifecycleEvent::PanelReady { .. }
                | WebviewLifecycleEvent::RetainContextChanged { .. } => {}
            }
        }
    }

    /// Push the active workbench `ColorTheme` and editor `FontMetrics` to every live webview,
    /// Simple Browser, and PDF Preview (`--vscode-*` CSS custom properties without DOM reload).
    pub fn apply_theme_to_all_webviews(&mut self) {
        let active_theme = self.theme.resolved_theme_for_config(&self.config);
        let font = self.font_metrics.clone();
        for wv in self.view.editor_area.webviews.values_mut() {
            wv.apply_theme(&active_theme, &font);
        }
        for wv in self.view.editor_area.split_webviews.values_mut() {
            wv.apply_theme(&active_theme, &font);
        }
        for wv in self.view.sidebar_webview_editors.values_mut() {
            wv.apply_theme(&active_theme, &font);
        }
        for sb in self.view.simple_browsers.values_mut() {
            sb.apply_theme(&active_theme, &font);
        }
        for pdf in self.view.pdf_previews.values_mut() {
            pdf.apply_theme(&active_theme, &font);
        }
    }

    /// Open (or focus) a built-in `SimpleBrowserView` tab for `initial_url` (or `simple-browser://...`).
    pub fn open_simple_browser(&mut self, initial_url: Option<&str>) -> String {
        let raw_target = initial_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.strip_prefix(SIMPLE_BROWSER_URI_PREFIX).unwrap_or(s));
        let tab_uri = match raw_target {
            Some(url) if !url.is_empty() => format!("{SIMPLE_BROWSER_URI_PREFIX}{url}"),
            _ => {
                self.webview_wiring.next_simple_browser_seq += 1;
                format!(
                    "{SIMPLE_BROWSER_URI_PREFIX}tab-{}",
                    self.webview_wiring.next_simple_browser_seq
                )
            }
        };
        if self.view.simple_browsers.contains_key(&tab_uri) {
            self.focus_webview_tab_by_key(&tab_uri);
            return tab_uri;
        }
        self.webview_wiring.next_simple_browser_seq += 1;
        let id = format!("simple-browser-{}", self.webview_wiring.next_simple_browser_seq);
        let ext_mgr = self
            .language_bridge
            .as_ref()
            .map(|b| (*b.webview_manager).clone());
        let mut sb = SimpleBrowserView::new(id, raw_target, ext_mgr);
        let active_theme = self.theme.resolved_theme_for_config(&self.config);
        sb.apply_theme(&active_theme, &self.font_metrics);
        let title = if sb.title.is_empty() {
            "Simple Browser".to_string()
        } else {
            sb.title.clone()
        };
        let gid = self.view.editor_area.model.active_group_id();
        if let Some(group) = self.view.editor_area.model.group_by_id_mut(gid) {
            group.open_tab(&tab_uri, &title, false);
        }
        self.view.simple_browsers.insert(tab_uri.clone(), sb);
        self.view.editor_area.sync_editor_focus();
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_focus_context_keys();
        tab_uri
    }

    /// Open a local `*.pdf` file in the built-in read-only [`PdfPreviewView`].
    pub fn open_pdf_file(&mut self, path: &Path, is_preview: bool) -> bool {
        let cleaned = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
        if !is_pdf_path(&cleaned.to_string_lossy()) {
            return false;
        }
        let uri = rustcode_platform::path_to_file_uri(&cleaned);
        if self.view.pdf_previews.contains_key(&uri) {
            self.focus_webview_tab_by_key(&uri);
            return true;
        }
        self.webview_wiring.next_pdf_seq += 1;
        let id = format!("pdf-preview-{}", self.webview_wiring.next_pdf_seq);
        let ext_mgr = self
            .language_bridge
            .as_ref()
            .map(|b| (*b.webview_manager).clone());
        let Ok(mut pdf) = PdfPreviewView::from_file(id, &cleaned, ext_mgr) else {
            return false;
        };
        let active_theme = self.theme.resolved_theme_for_config(&self.config);
        pdf.apply_theme(&active_theme, &self.font_metrics);
        let title = cleaned
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("document.pdf")
            .to_string();
        let gid = self.view.editor_area.model.active_group_id();
        if let Some(group) = self.view.editor_area.model.group_by_id_mut(gid) {
            group.open_tab(&uri, &title, is_preview);
        }
        self.view.pdf_previews.insert(uri, pdf);
        self.view.editor_area.sync_editor_focus();
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_focus_context_keys();
        true
    }

    /// Poll outbound messages and actions for all open `SimpleBrowserView` and `PdfPreviewView`
    /// tabs, and drop views whose editor tabs have been closed.
    pub fn poll_builtin_webview_tabs(&mut self) -> bool {
        let mut changed = false;

        // Clean up views whose tabs were closed in every editor group.
        let mut open_uris = std::collections::HashSet::new();
        for group in &self.view.editor_area.model.groups {
            for tab in &group.tabs {
                open_uris.insert(tab.uri.clone());
            }
        }
        let before_sb = self.view.simple_browsers.len();
        self.view
            .simple_browsers
            .retain(|uri, _| open_uris.contains(uri));
        let before_pdf = self.view.pdf_previews.len();
        self.view
            .pdf_previews
            .retain(|uri, _| open_uris.contains(uri));
        if self.view.simple_browsers.len() != before_sb
            || self.view.pdf_previews.len() != before_pdf
        {
            changed = true;
        }

        let mut external_urls = Vec::new();
        let mut title_updates = Vec::new();
        for (uri, sb) in &mut self.view.simple_browsers {
            sb.poll_messages();
            while let Some(act) = sb.take_last_action() {
                changed = true;
                match act {
                    SimpleBrowserAction::OpenExternal(url) => external_urls.push(url),
                    SimpleBrowserAction::TitleChanged(title) => {
                        title_updates.push((uri.clone(), title));
                    }
                    SimpleBrowserAction::Navigate(_) | SimpleBrowserAction::Reload(_) => {}
                }
            }
        }
        for url in external_urls {
            let _ = self.open_external_url(&url);
        }
        for (uri, title) in title_updates {
            for group in &mut self.view.editor_area.model.groups {
                for tab in &mut group.tabs {
                    if tab.uri == uri && !title.trim().is_empty() {
                        tab.title = title.clone();
                    }
                }
            }
        }

        for pdf in self.view.pdf_previews.values_mut() {
            pdf.poll_messages();
            if pdf.take_last_action().is_some() {
                changed = true;
            }
        }
        changed
    }

    /// Register all active GPU overlays into `self.webview_occlusion` for this frame.
    fn collect_active_gpu_overlays(&mut self, bounds: Rect, eff_editor_rect: Rect) {
        self.webview_occlusion.begin_frame();
        if !bounds.is_finite_positive() {
            return;
        }
        let regions = self.view.compute_regions(bounds);

        if self.view.prompt_overlay.is_open() {
            let w = 600.0f32.min(bounds.width() * 0.8).max(200.0);
            let h = 340.0f32.min(bounds.height() * 0.6).max(120.0);
            let r = Rect::from_xywh(
                bounds.min_x() + (bounds.width() - w) * 0.5,
                bounds.min_y() + 36.0,
                w,
                h,
            );
            self.webview_occlusion
                .register_overlay("prompt_overlay", OverlayKind::QuickInput, r);
        }
        if self.view.is_command_palette_open {
            self.webview_occlusion.register_overlay(
                "command_palette",
                OverlayKind::CommandPalette,
                bounds,
            );
        }
        if self.view.context_menu.is_open {
            self.webview_occlusion.register_overlay(
                "context_menu",
                OverlayKind::ContextMenu,
                bounds,
            );
        }
        if self.view.layout.title_bar_visible && self.view.title_bar.is_dropdown_open() {
            let menu_r = Rect::from_xywh(
                bounds.min_x(),
                regions.title_bar.max_y(),
                bounds.width(),
                (360.0 * self.view.layout.title_scale())
                    .min((bounds.height() - regions.title_bar.height()).max(0.0)),
            );
            self.webview_occlusion
                .register_overlay("menubar_dropdown", OverlayKind::MenuBar, menu_r);
        }
        if self.view.notifications.has_modal() {
            self.webview_occlusion
                .register_overlay("notification_modal", OverlayKind::Modal, bounds);
        }
        if self.view.notifications.is_center_open() || !self.view.notifications.is_empty() {
            let toast_w = 420.0f32.min(bounds.width());
            let toast_h = if self.view.notifications.is_center_open() {
                360.0f32.min(bounds.height())
            } else {
                let count = self.view.notifications.notifications().len().min(4) as f32;
                (count * 76.0).min(bounds.height() * 0.5)
            };
            if toast_h > 0.0 {
                let status_h = if self.view.layout.status_bar_visible {
                    regions.status_bar.height()
                } else {
                    0.0
                };
                let toast_r = Rect::from_xywh(
                    (bounds.max_x() - toast_w - 12.0).max(bounds.min_x()),
                    (bounds.max_y() - status_h - toast_h - 8.0).max(bounds.min_y()),
                    toast_w,
                    toast_h,
                );
                self.webview_occlusion.register_overlay(
                    "notifications",
                    OverlayKind::Notification,
                    toast_r,
                );
            }
        }
        if self.view.activity_bar.is_popup_open() || self.view.status_bar.has_overlay_open() {
            self.webview_occlusion
                .register_overlay("chrome_tooltip_popup", OverlayKind::Tooltip, bounds);
        }
        if self.view.debug_hover.is_visible {
            let hover_r = Rect::from_xywh(
                eff_editor_rect.min_x() + 24.0,
                eff_editor_rect.min_y() + 24.0,
                360.0f32.min(eff_editor_rect.width()),
                200.0f32.min(eff_editor_rect.height()),
            );
            self.webview_occlusion
                .register_overlay("debug_hover", OverlayKind::HoverWidget, hover_r);
        }
        if let Some(ed) = self.view.editor_area.active_editor() {
            if ed.find_replace.is_visible {
                let fw = 380.0f32.min(eff_editor_rect.width());
                let fh = 68.0f32.min(eff_editor_rect.height());
                let fr = Rect::from_xywh(
                    (eff_editor_rect.max_x() - fw - 16.0).max(eff_editor_rect.min_x()),
                    eff_editor_rect.min_y() + 36.0,
                    fw,
                    fh,
                );
                self.webview_occlusion
                    .register_overlay("editor_find", OverlayKind::FindWidget, fr);
            }
        }
        if self.view.refactor_preview.is_visible {
            self.webview_occlusion
                .register_overlay("refactor_preview", OverlayKind::Modal, bounds);
        }
        if self.view.peek_hierarchy.is_open
            || self.view.gutter_diff_peek.is_open
            || self.view.testing_view.is_peek_open()
        {
            let margin = 20.0f32.min(eff_editor_rect.width() * 0.08);
            let w = (eff_editor_rect.width() - margin * 2.0)
                .max(200.0)
                .min(eff_editor_rect.width());
            let h = (eff_editor_rect.height() * 0.48)
                .clamp(160.0, 360.0)
                .min(eff_editor_rect.height());
            let peek_r = Rect::from_xywh(
                eff_editor_rect.min_x() + ((eff_editor_rect.width() - w) * 0.5).max(0.0),
                eff_editor_rect.min_y() + ((eff_editor_rect.height() - h) * 0.35).max(0.0),
                w,
                h,
            );
            self.webview_occlusion
                .register_overlay("inline_peek", OverlayKind::Modal, peek_r);
        }
    }

    /// Reconcile native child WebView bounds, visibility, and Z-order occlusion against all active
    /// GPU overlays (covering editor, split, sidebar, Simple Browser, and PDF Preview webviews).
    pub fn sync_webview_occlusion_and_presentation(
        &mut self,
        bounds: Rect,
        window_visible: bool,
        force_bounds: bool,
    ) {
        if self.view.editor_area.webviews.is_empty()
            && self.view.editor_area.split_webviews.is_empty()
            && self.view.sidebar_webview_editors.is_empty()
            && self.view.simple_browsers.is_empty()
            && self.view.pdf_previews.is_empty()
        {
            self.webview_occlusion.begin_frame();
            return;
        }
        if !bounds.is_finite_positive() {
            self.webview_occlusion.begin_frame();
            self.view
                .editor_area
                .sync_webview_presentation(Rect::zero(), false, false, false);
            for wv in self.view.sidebar_webview_editors.values_mut() {
                wv.set_focused(false);
                wv.set_visible(false);
            }
            for sb in self.view.simple_browsers.values_mut() {
                sb.webview.set_focused(false);
                sb.webview.set_visible(false);
            }
            for pdf in self.view.pdf_previews.values_mut() {
                pdf.webview.set_focused(false);
                pdf.webview.set_visible(false);
            }
            return;
        }

        let regions = self.view.compute_regions(bounds);
        let (_, eff_editor_rect) = self.view.split_trust_banner_rect(regions.editor_area);
        self.collect_active_gpu_overlays(bounds, eff_editor_rect);

        let group_rects = self
            .view
            .editor_area
            .model
            .compute_group_rects(eff_editor_rect);
        let active_group_id = self.view.editor_area.model.active_group_id();
        let active_tabs_by_group: Vec<(usize, String, Rect)> = group_rects
            .iter()
            .filter_map(|(gid, grect)| {
                let uri = self
                    .view
                    .editor_area
                    .model
                    .group_by_id(*gid)
                    .and_then(|g| g.active_tab())
                    .map(|t| t.uri.clone())?;
                let content = self.view.editor_area.content_rect_for_group(*gid, *grect);
                Some((*gid, uri, content))
            })
            .collect();

        // First let `editor_area` perform standard bounds sync for native child views.
        let allow_editor_focus =
            window_visible && self.view.focused_region == FocusedRegion::Editor;
        self.view.editor_area.sync_webview_presentation(
            eff_editor_rect,
            window_visible,
            allow_editor_focus,
            force_bounds,
        );

        // Apply deterministic occlusion decisions to primary editor webviews.
        let mut primary_keys: Vec<String> = self
            .view
            .editor_area
            .webviews
            .keys()
            .cloned()
            .collect();
        primary_keys.sort();
        for uri in primary_keys {
            let active_rect = active_tabs_by_group
                .iter()
                .find(|(_, u, _)| u == &uri)
                .map(|(gid, _, r)| (*gid, *r));
            let reg_id = format!("editor:{uri}");
            let (rect, logical_visible) = match active_rect {
                Some((_, r)) if window_visible && r.is_finite_positive() => (r, true),
                _ => (Rect::zero(), false),
            };
            self.webview_occlusion
                .register_webview(&reg_id, rect, logical_visible);
            if let Some(wv) = self.view.editor_area.webviews.get_mut(&uri) {
                let decision = self.webview_occlusion.apply_to_webview(&reg_id, wv);
                if decision.is_native_visible() {
                    if force_bounds {
                        wv.force_sync_backend_bounds(rect);
                    }
                    let focused = allow_editor_focus
                        && active_rect.is_some_and(|(gid, _)| gid == active_group_id);
                    wv.set_focused(focused);
                } else {
                    wv.set_focused(false);
                }
            }
        }

        // Split editor webviews.
        let split_keys: Vec<(usize, String)> = self
            .view
            .editor_area
            .split_webviews
            .keys()
            .cloned()
            .collect();
        for (gid, uri) in split_keys {
            let active_rect = active_tabs_by_group
                .iter()
                .find(|(g, u, _)| *g == gid && u == &uri)
                .map(|(_, _, r)| *r);
            let reg_id = format!("split:{gid}:{uri}");
            let (rect, logical_visible) = match active_rect {
                Some(r) if window_visible && r.is_finite_positive() => (r, true),
                _ => (Rect::zero(), false),
            };
            self.webview_occlusion
                .register_webview(&reg_id, rect, logical_visible);
            if let Some(wv) = self.view.editor_area.split_webviews.get_mut(&(gid, uri)) {
                let decision = self.webview_occlusion.apply_to_webview(&reg_id, wv);
                if decision.is_native_visible() {
                    if force_bounds {
                        wv.force_sync_backend_bounds(rect);
                    }
                    wv.set_focused(allow_editor_focus && gid == active_group_id);
                } else {
                    wv.set_focused(false);
                }
            }
        }

        // Simple Browser views.
        let sb_keys: Vec<String> = self.view.simple_browsers.keys().cloned().collect();
        for uri in sb_keys {
            let active_rect = active_tabs_by_group
                .iter()
                .find(|(_, u, _)| u == &uri)
                .map(|(gid, _, r)| (*gid, SimpleBrowserView::content_bounds(*r)));
            let reg_id = format!("simple-browser:{uri}");
            let (rect, logical_visible) = match active_rect {
                Some((_, r)) if window_visible && r.is_finite_positive() => (r, true),
                _ => (Rect::zero(), false),
            };
            self.webview_occlusion
                .register_webview(&reg_id, rect, logical_visible);
            if let Some(sb) = self.view.simple_browsers.get_mut(&uri) {
                if logical_visible {
                    if force_bounds {
                        sb.webview.force_sync_backend_bounds(rect);
                    } else {
                        sb.webview.sync_backend_bounds(rect);
                    }
                }
                let decision = self.webview_occlusion.apply_to_webview(&reg_id, &mut sb.webview);
                sb.webview.set_focused(
                    decision.is_native_visible()
                        && allow_editor_focus
                        && active_rect.is_some_and(|(gid, _)| gid == active_group_id),
                );
            }
        }

        // PDF Preview views.
        let pdf_keys: Vec<String> = self.view.pdf_previews.keys().cloned().collect();
        for uri in pdf_keys {
            let active_rect = active_tabs_by_group
                .iter()
                .find(|(_, u, _)| u == &uri)
                .map(|(gid, _, r)| (*gid, *r));
            let reg_id = format!("pdf-preview:{uri}");
            if let Some(pdf) = self.view.pdf_previews.get_mut(&uri) {
                let (rect, logical_visible) = match active_rect {
                    Some((_, r)) if window_visible && r.is_finite_positive() => {
                        let cr = pdf.content_bounds(r);
                        (cr, cr.is_finite_positive())
                    }
                    _ => (Rect::zero(), false),
                };
                self.webview_occlusion
                    .register_webview(&reg_id, rect, logical_visible);
                if logical_visible {
                    if force_bounds {
                        pdf.webview.force_sync_backend_bounds(rect);
                    } else {
                        pdf.webview.sync_backend_bounds(rect);
                    }
                }
                let decision = self
                    .webview_occlusion
                    .apply_to_webview(&reg_id, &mut pdf.webview);
                pdf.webview.set_focused(
                    decision.is_native_visible()
                        && allow_editor_focus
                        && active_rect.is_some_and(|(gid, _)| gid == active_group_id),
                );
            }
        }

        // Sidebar webview views.
        let active_sidebar = self.view.layout.active_sidebar_view.clone();
        let sidebar_allows = window_visible
            && self.view.layout.sidebar_visible
            && regions.sidebar.is_finite_positive()
            && !matches!(
                active_sidebar.as_str(),
                "explorer"
                    | "workbench.view.explorer"
                    | "scm"
                    | "workbench.view.scm"
                    | "debug"
                    | "workbench.view.debug"
                    | "search"
                    | "workbench.view.search"
                    | "extensions"
                    | "workbench.view.extensions"
                    | "testing"
                    | "workbench.view.testing"
                    | "hierarchy"
                    | "workbench.view.hierarchy"
            );
        let sb_view_keys: Vec<String> = self
            .view
            .sidebar_webview_editors
            .keys()
            .cloned()
            .collect();
        for id in sb_view_keys {
            let logical_visible = sidebar_allows && id == active_sidebar;
            let rect = if logical_visible {
                regions.sidebar
            } else {
                Rect::zero()
            };
            let reg_id = format!("sidebar:{id}");
            self.webview_occlusion
                .register_webview(&reg_id, rect, logical_visible);
            if let Some(wv) = self.view.sidebar_webview_editors.get_mut(&id) {
                if logical_visible {
                    if force_bounds {
                        wv.force_sync_backend_bounds(rect);
                    } else {
                        wv.sync_backend_bounds(rect);
                    }
                }
                let decision = self.webview_occlusion.apply_to_webview(&reg_id, wv);
                wv.set_focused(
                    decision.is_native_visible()
                        && self.view.focused_region == FocusedRegion::Sidebar,
                );
            }
        }
    }

    /// Handle built-in Simple Browser commands (`simpleBrowser.show`, `simpleBrowser.api.open`).
    pub(super) fn handle_webview_wiring_command(&mut self, command_id: &str) -> bool {
        match command_id {
            "simpleBrowser.show" | "simpleBrowser.api.open" => {
                self.pending_local_prompt = Some(PendingLocalPrompt::SimpleBrowserUrlInput);
                self.view.prompt_overlay.open_local_input_box(
                    "simpleBrowser.show",
                    Some("Simple Browser: Show".to_string()),
                    Some("Enter an http:// or https:// URL to open".to_string()),
                    Some("https://example.com".to_string()),
                    Some("https://".to_string()),
                );
                true
            }
            cmd if is_simple_browser_uri(cmd) => {
                self.open_simple_browser(Some(cmd));
                true
            }
            _ => false,
        }
    }
}
