//! Native child WebView Z-order occlusion coordinator.
//!
//! OS child WebViews (`wry` / WebView2 / WKWebView / WebKitGTK) are native HWND / NSView /
//! GtkWidget surfaces rendered above the parent WGPU swapchain. Without coordination, any
//! non-modal GPU overlay (QuickInput, command palette, context menus, dropdowns, notifications,
//! hover widgets, tooltips) would render *behind* the native WebView.
//!
//! [`OverlayOcclusionCoordinator`] tracks every active GPU overlay rect for the current frame
//! and resolves deterministic hide/restore decisions for each native WebView region so that
//! overlapped child WebViews smoothly swap to a GPU snapshot/placeholder card and restore the
//! instant overlays clear.

use rustcode_platform::render::Rect;
use std::collections::BTreeMap;

/// Category of non-modal or modal GPU overlay rendered in the WGPU scene graph.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OverlayKind {
    QuickInput,
    CommandPalette,
    ContextMenu,
    MenuBar,
    Notification,
    Tooltip,
    HoverWidget,
    FindWidget,
    Modal,
    Custom(String),
}

impl OverlayKind {
    pub fn label(&self) -> &str {
        match self {
            Self::QuickInput => "Quick Input",
            Self::CommandPalette => "Command Palette",
            Self::ContextMenu => "Context Menu",
            Self::MenuBar => "Menu",
            Self::Notification => "Notification",
            Self::Tooltip => "Tooltip",
            Self::HoverWidget => "Hover",
            Self::FindWidget => "Find Widget",
            Self::Modal => "Dialog",
            Self::Custom(name) => name.as_str(),
        }
    }
}

/// Active GPU overlay rectangle reported during workbench layout/render.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveOverlayRect {
    pub id: String,
    pub kind: OverlayKind,
    pub bounds: Rect,
}

/// Strategy applied when a native child WebView overlaps one or more GPU overlays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcclusionStrategy {
    /// Hide the native child surface and paint the cached GPU snapshot / fallback nodes.
    #[default]
    HideWithSnapshot,
    /// Shrink/clip the native child surface to the largest unobstructed sub-rect if available,
    /// otherwise hide with snapshot.
    ClipOrHide,
}

/// Computed visibility / geometry decision for a single native child WebView.
#[derive(Debug, Clone, PartialEq)]
pub enum OcclusionDecision {
    /// WebView is logically hidden (not active tab / collapsed sidebar).
    Hidden,
    /// No active GPU overlay overlaps this WebView; native surface stays visible at full bounds.
    Visible { bounds: Rect },
    /// Overlapped by one or more GPU overlays and shrunk to a safe non-overlapping sub-rect.
    Clipped {
        visible_bounds: Rect,
        overlapping_overlays: Vec<String>,
    },
    /// Overlapped by one or more GPU overlays; hide native surface and draw GPU placeholder.
    Occluded {
        overlapping_overlays: Vec<String>,
        overlap_area: f32,
        primary_reason: String,
    },
}

impl OcclusionDecision {
    pub fn is_native_visible(&self) -> bool {
        matches!(self, Self::Visible { .. } | Self::Clipped { .. })
    }

    pub fn is_occluded(&self) -> bool {
        matches!(self, Self::Occluded { .. })
    }
}

#[derive(Debug, Clone)]
struct RegisteredWebview {
    bounds: Rect,
    logical_visible: bool,
    strategy: OcclusionStrategy,
}

/// Per-window coordinator reconciling GPU overlay bounds against native child WebViews.
#[derive(Debug, Clone, Default)]
pub struct OverlayOcclusionCoordinator {
    overlays: BTreeMap<String, ActiveOverlayRect>,
    webviews: BTreeMap<String, RegisteredWebview>,
    default_strategy: OcclusionStrategy,
}

impl OverlayOcclusionCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_default_strategy(mut self, strategy: OcclusionStrategy) -> Self {
        self.default_strategy = strategy;
        self
    }

    /// Clear all per-frame overlay rectangles at the start of a layout/render pass.
    pub fn begin_frame(&mut self) {
        self.overlays.clear();
    }

    /// Register or update an active GPU overlay rectangle. Non-finite or empty rects are ignored.
    pub fn register_overlay(&mut self, id: impl Into<String>, kind: OverlayKind, bounds: Rect) {
        if !bounds.is_finite_positive() {
            return;
        }
        let id = id.into();
        self.overlays.insert(
            id.clone(),
            ActiveOverlayRect { id, kind, bounds },
        );
    }

    /// Remove a previously registered overlay by id.
    pub fn remove_overlay(&mut self, id: &str) -> bool {
        self.overlays.remove(id).is_some()
    }

    /// Number of currently active GPU overlays.
    pub fn overlay_count(&self) -> usize {
        self.overlays.len()
    }

    /// Inspect active GPU overlays.
    pub fn active_overlays(&self) -> Vec<&ActiveOverlayRect> {
        self.overlays.values().collect()
    }

    /// Register or update a native child WebView region's bounds and logical visibility.
    pub fn register_webview(
        &mut self,
        webview_id: impl Into<String>,
        bounds: Rect,
        logical_visible: bool,
    ) {
        let strategy = self.default_strategy;
        self.register_webview_with_strategy(webview_id, bounds, logical_visible, strategy);
    }

    /// Register or update a WebView region with an explicit [`OcclusionStrategy`].
    pub fn register_webview_with_strategy(
        &mut self,
        webview_id: impl Into<String>,
        bounds: Rect,
        logical_visible: bool,
        strategy: OcclusionStrategy,
    ) {
        self.webviews.insert(
            webview_id.into(),
            RegisteredWebview {
                bounds,
                logical_visible,
                strategy,
            },
        );
    }

    /// Unregister a closed/disposed WebView.
    pub fn unregister_webview(&mut self, webview_id: &str) -> bool {
        self.webviews.remove(webview_id).is_some()
    }

    /// Compute the [`OcclusionDecision`] for an arbitrary `(bounds, logical_visible)` pair.
    pub fn evaluate_rect(
        &self,
        bounds: Rect,
        logical_visible: bool,
        strategy: OcclusionStrategy,
    ) -> OcclusionDecision {
        if !logical_visible || !bounds.is_finite_positive() {
            return OcclusionDecision::Hidden;
        }

        let mut overlapping_ids = Vec::new();
        let mut overlapping_rects = Vec::new();
        let mut overlap_area = 0.0f32;
        let mut primary_reason: Option<String> = None;

        for overlay in self.overlays.values() {
            if let Some(inter) = bounds.intersect(&overlay.bounds) {
                if inter.is_finite_positive() {
                    let area = inter.width() * inter.height();
                    if area.is_finite() && area > 0.0 {
                        overlap_area += area;
                        overlapping_ids.push(overlay.id.clone());
                        overlapping_rects.push(inter);
                        if primary_reason.is_none() {
                            primary_reason = Some(overlay.kind.label().to_string());
                        }
                    }
                }
            }
        }

        if overlapping_ids.is_empty() {
            return OcclusionDecision::Visible { bounds };
        }

        if strategy == OcclusionStrategy::ClipOrHide && overlapping_rects.len() == 1 {
            if let Some(safe_sub) = largest_unobstructed_subrect(bounds, overlapping_rects[0]) {
                // Only keep native clipped surface if at least 40% area remains and it is usable.
                let orig_area = bounds.width() * bounds.height();
                let sub_area = safe_sub.width() * safe_sub.height();
                if orig_area > 0.0
                    && sub_area / orig_area >= 0.40
                    && safe_sub.width() >= 120.0
                    && safe_sub.height() >= 80.0
                {
                    return OcclusionDecision::Clipped {
                        visible_bounds: safe_sub,
                        overlapping_overlays: overlapping_ids,
                    };
                }
            }
        }

        OcclusionDecision::Occluded {
            overlapping_overlays: overlapping_ids,
            overlap_area,
            primary_reason: primary_reason.unwrap_or_else(|| "Overlay".to_string()),
        }
    }

    /// Compute the decision for a registered WebView id.
    pub fn decision_for(&self, webview_id: &str) -> OcclusionDecision {
        match self.webviews.get(webview_id) {
            Some(wv) => self.evaluate_rect(wv.bounds, wv.logical_visible, wv.strategy),
            None => OcclusionDecision::Hidden,
        }
    }

    /// Compute decisions for all registered WebViews.
    pub fn resolve_all(&self) -> BTreeMap<String, OcclusionDecision> {
        self.webviews
            .iter()
            .map(|(id, wv)| {
                (
                    id.clone(),
                    self.evaluate_rect(wv.bounds, wv.logical_visible, wv.strategy),
                )
            })
            .collect()
    }

    /// Apply the resolved occlusion decision directly to a [`super::WebviewEditorView`].
    pub fn apply_to_webview(
        &self,
        webview_id: &str,
        webview: &mut super::WebviewEditorView,
    ) -> OcclusionDecision {
        let decision = self.decision_for(webview_id);
        match &decision {
            OcclusionDecision::Hidden => {
                webview.set_occluded(false, None);
                webview.set_visible(false);
            }
            OcclusionDecision::Visible { bounds } => {
                webview.set_occluded(false, None);
                webview.set_visible(true);
                webview.sync_backend_bounds(*bounds);
            }
            OcclusionDecision::Clipped { visible_bounds, .. } => {
                webview.set_occluded(false, None);
                webview.set_visible(true);
                webview.sync_backend_bounds(*visible_bounds);
            }
            OcclusionDecision::Occluded { primary_reason, .. } => {
                webview.set_occluded(true, Some(primary_reason.clone()));
            }
        }
        decision
    }
}

/// Compute the largest axis-aligned rectangle inside `outer` that does not overlap `cut`.
fn largest_unobstructed_subrect(outer: Rect, cut: Rect) -> Option<Rect> {
    let candidates = [
        // Above cut
        Rect::from_xywh(
            outer.min_x(),
            outer.min_y(),
            outer.width(),
            (cut.min_y() - outer.min_y()).max(0.0),
        ),
        // Below cut
        Rect::from_xywh(
            outer.min_x(),
            cut.max_y(),
            outer.width(),
            (outer.max_y() - cut.max_y()).max(0.0),
        ),
        // Left of cut
        Rect::from_xywh(
            outer.min_x(),
            outer.min_y(),
            (cut.min_x() - outer.min_x()).max(0.0),
            outer.height(),
        ),
        // Right of cut
        Rect::from_xywh(
            cut.max_x(),
            outer.min_y(),
            (outer.max_x() - cut.max_x()).max(0.0),
            outer.height(),
        ),
    ];

    candidates
        .into_iter()
        .filter(|r| r.is_finite_positive())
        .max_by(|a, b| {
            let aa = a.width() * a.height();
            let ba = b.width() * b.height();
            aa.total_cmp(&ba)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_occlusion_hide_and_restore_on_overlay_lifecycle() {
        let mut coord = OverlayOcclusionCoordinator::new();
        let wv_rect = Rect::from_xywh(200.0, 40.0, 800.0, 600.0);
        coord.register_webview("wv_main", wv_rect, true);

        // No overlays -> visible
        assert_eq!(
            coord.decision_for("wv_main"),
            OcclusionDecision::Visible { bounds: wv_rect }
        );

        // Non-overlapping sidebar tooltip -> still visible
        coord.register_overlay(
            "tip_1",
            OverlayKind::Tooltip,
            Rect::from_xywh(10.0, 100.0, 150.0, 28.0),
        );
        assert!(coord.decision_for("wv_main").is_native_visible());

        // Command palette overlaps top-center -> occluded
        coord.register_overlay(
            "palette",
            OverlayKind::CommandPalette,
            Rect::from_xywh(350.0, 50.0, 500.0, 260.0),
        );
        let dec = coord.decision_for("wv_main");
        assert!(dec.is_occluded());
        assert!(!dec.is_native_visible());

        // Non-finite overlay ignored safely
        coord.register_overlay(
            "bad",
            OverlayKind::Notification,
            Rect::from_xywh(f32::NAN, 0.0, 100.0, 100.0),
        );
        assert_eq!(coord.overlay_count(), 2);

        // Removing command palette restores visibility immediately
        assert!(coord.remove_overlay("palette"));
        assert_eq!(
            coord.decision_for("wv_main"),
            OcclusionDecision::Visible { bounds: wv_rect }
        );
    }

    #[test]
    fn test_occlusion_clip_or_hide_subrect() {
        let mut coord = OverlayOcclusionCoordinator::new();
        let wv_rect = Rect::from_xywh(0.0, 0.0, 1000.0, 800.0);
        coord.register_webview_with_strategy("wv_clip", wv_rect, true, OcclusionStrategy::ClipOrHide);
        // Small notification toast at bottom-right
        coord.register_overlay(
            "toast",
            OverlayKind::Notification,
            Rect::from_xywh(700.0, 720.0, 280.0, 60.0),
        );
        match coord.decision_for("wv_clip") {
            OcclusionDecision::Clipped { visible_bounds, .. } => {
                assert!(visible_bounds.max_y() <= 720.0 || visible_bounds.max_x() <= 700.0);
            }
            other => panic!("expected Clipped decision, got {other:?}"),
        }
    }
}
