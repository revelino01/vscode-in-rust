//! Where each tab of the last session goes back to.
//!
//! A session is restored in two steps: saved files open first, then unsaved (hot-exit) buffers
//! come back from their backups. Backups open in whichever group is active, so without a plan
//! an `Untitled-1` that sat in the left group would land in the right one and take focus. The
//! plan records each group's tab order and active tab, plus the active group, and is applied
//! again once the backups are open, as VS Code restores the active editor last.

use super::EditorAreaView;

/// Tab order and active tab of one restored group.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionGroupPlan {
    /// The group's id in the restored model.
    pub group_id: usize,
    /// Tab URIs in strip order, saved and unsaved ones alike.
    pub uris: Vec<String>,
    pub active_uri: Option<String>,
}

/// Tab placement of a whole restored editor area.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionTabPlan {
    pub groups: Vec<SessionGroupPlan>,
    /// The group that had focus when the session was saved.
    pub active_group_id: Option<usize>,
}

impl EditorAreaView {
    /// Move every tab named in `plan` into its group and position, then focus the saved active
    /// tab of each group and the saved active group. Tabs the plan does not name keep their
    /// place after the named ones; names with no open tab (an empty untitled file that had no
    /// backup) are skipped.
    pub fn apply_session_tab_plan(&mut self, plan: &SessionTabPlan) {
        for group_plan in &plan.groups {
            let target = group_plan.group_id;
            if self.model.group_by_id(target).is_none() {
                continue;
            }
            for uri in &group_plan.uris {
                let in_target = self
                    .model
                    .group_by_id(target)
                    .is_some_and(|g| g.tabs.iter().any(|t| &t.uri == uri));
                if in_target {
                    continue;
                }
                // Only a tab that no other planned group claims may be moved here.
                let source = self.model.groups.iter().find_map(|g| {
                    let idx = g.tabs.iter().position(|t| &t.uri == uri)?;
                    let claimed_there = plan
                        .groups
                        .iter()
                        .any(|p| p.group_id == g.id && p.uris.iter().any(|u| u == uri));
                    (!claimed_there).then_some((g.id, idx))
                });
                if let Some((from_group, from_index)) = source {
                    self.move_tab_to_group(from_group, from_index, target);
                }
            }
        }

        for group_plan in &plan.groups {
            let Some(group) = self.model.group_by_id_mut(group_plan.group_id) else {
                continue;
            };
            let rank = |uri: &str| {
                group_plan
                    .uris
                    .iter()
                    .position(|u| u == uri)
                    .unwrap_or(usize::MAX)
            };
            // A stable sort keeps unnamed tabs in their order; pinned tabs stay in front.
            group.tabs.sort_by_key(|t| (!t.is_pinned, rank(&t.uri)));
            let active = group_plan
                .active_uri
                .as_deref()
                .and_then(|uri| group.tabs.iter().position(|t| t.uri == uri))
                .or_else(|| {
                    // The saved active tab is gone: take the nearest one before it.
                    let wanted = rank(group_plan.active_uri.as_deref()?);
                    group_plan.uris[..wanted.min(group_plan.uris.len())]
                        .iter()
                        .rev()
                        .find_map(|u| group.tabs.iter().position(|t| &t.uri == u))
                })
                .or(group.active_tab_index.filter(|&i| i < group.tabs.len()));
            if let Some(idx) = active {
                group.select_single_tab(idx);
            } else {
                group.active_tab_index = None;
                group.clear_multi_selection();
            }
            self.invalidate_tab_pointers_for_group(group_plan.group_id);
        }

        if let Some(group_id) = plan.active_group_id {
            self.model.focus_group(group_id);
        }
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    /// Apply the plan left by the session restore, if any, and forget it.
    pub fn apply_pending_session_tab_plan(&mut self) {
        if let Some(plan) = self.pending_session_tab_plan.take() {
            self.apply_session_tab_plan(&plan);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor_area::SplitDirection;

    fn open(view: &mut EditorAreaView, uri: &str) {
        let title = uri.rsplit(['/', ':']).next().unwrap_or(uri).to_string();
        view.open_file(uri, &title, "text\n", false);
    }

    fn tab_uris(view: &EditorAreaView, group_id: usize) -> Vec<String> {
        view.model
            .group_by_id(group_id)
            .map(|g| g.tabs.iter().map(|t| t.uri.clone()).collect())
            .unwrap_or_default()
    }

    fn active_uri(view: &EditorAreaView, group_id: usize) -> Option<String> {
        view.model
            .group_by_id(group_id)
            .and_then(|g| g.active_tab().map(|t| t.uri.clone()))
    }

    #[test]
    fn untitled_backup_goes_back_to_its_group_and_focus_returns() {
        let mut view = EditorAreaView::default();
        let left = view.model.active_group_id();
        open(&mut view, "file:///p/order.json");
        let right = view.model.split_active_group(SplitDirection::Horizontal);
        view.model.focus_group(right);
        // The session restore empties a new group before filling it.
        view.model.current_group().tabs.clear();
        view.model.current_group().active_tab_index = None;
        open(&mut view, "file:///p/main.rs");
        // The backup opens last, in the active (right) group.
        open(&mut view, "untitled:Untitled-1");
        assert_eq!(view.model.active_group_id(), right);

        let plan = SessionTabPlan {
            groups: vec![
                SessionGroupPlan {
                    group_id: left,
                    uris: vec!["untitled:Untitled-1".into(), "file:///p/order.json".into()],
                    active_uri: Some("file:///p/order.json".into()),
                },
                SessionGroupPlan {
                    group_id: right,
                    uris: vec!["file:///p/main.rs".into()],
                    active_uri: Some("file:///p/main.rs".into()),
                },
            ],
            active_group_id: Some(left),
        };
        view.apply_session_tab_plan(&plan);

        assert_eq!(
            tab_uris(&view, left),
            vec!["untitled:Untitled-1", "file:///p/order.json"]
        );
        assert_eq!(tab_uris(&view, right), vec!["file:///p/main.rs"]);
        assert_eq!(view.model.active_group_id(), left);
        assert_eq!(
            active_uri(&view, left).as_deref(),
            Some("file:///p/order.json")
        );
        assert!(view.editor_for_group(left, "untitled:Untitled-1").is_some());
    }

    #[test]
    fn single_group_keeps_saved_active_tab_over_a_late_backup() {
        let mut view = EditorAreaView::default();
        let gid = view.model.active_group_id();
        open(&mut view, "file:///p/a.rs");
        open(&mut view, "file:///p/order.json");
        open(&mut view, "untitled:Untitled-1");
        assert_eq!(
            active_uri(&view, gid).as_deref(),
            Some("untitled:Untitled-1")
        );

        view.pending_session_tab_plan = Some(SessionTabPlan {
            groups: vec![SessionGroupPlan {
                group_id: gid,
                uris: vec![
                    "file:///p/a.rs".into(),
                    "untitled:Untitled-1".into(),
                    "file:///p/order.json".into(),
                ],
                active_uri: Some("file:///p/order.json".into()),
            }],
            active_group_id: Some(gid),
        });
        view.apply_pending_session_tab_plan();
        assert!(view.pending_session_tab_plan.is_none());
        assert_eq!(
            tab_uris(&view, gid),
            vec![
                "file:///p/a.rs",
                "untitled:Untitled-1",
                "file:///p/order.json"
            ]
        );
        assert_eq!(
            active_uri(&view, gid).as_deref(),
            Some("file:///p/order.json")
        );
    }

    #[test]
    fn missing_active_tab_falls_back_to_the_one_before_it() {
        let mut view = EditorAreaView::default();
        let gid = view.model.active_group_id();
        open(&mut view, "file:///p/a.rs");
        open(&mut view, "file:///p/b.rs");
        view.apply_session_tab_plan(&SessionTabPlan {
            groups: vec![SessionGroupPlan {
                group_id: gid,
                uris: vec![
                    "file:///p/a.rs".into(),
                    "untitled:Untitled-3".into(),
                    "file:///p/b.rs".into(),
                ],
                active_uri: Some("untitled:Untitled-3".into()),
            }],
            active_group_id: None,
        });
        assert_eq!(active_uri(&view, gid).as_deref(), Some("file:///p/a.rs"));
    }
}
