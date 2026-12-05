//! Continuous Run (watch mode) state and file-save invalidation queue for Test Explorer.

use crate::testing::filter::uris_refer_to_same_file;
use rustcode_ext_host::testing::{ExtTestControllerState, ExtTestItemState};
use std::collections::{HashMap, HashSet};

/// A queued test run triggered when a watched file is saved during Continuous Run mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuousRunTrigger {
    pub controller_id: String,
    /// Specific test/suite item IDs to re-run, or empty to run the entire controller.
    pub include_item_ids: Vec<String>,
    pub reason_uri: String,
}

#[derive(Debug, Default, Clone)]
pub struct ContinuousRunManager {
    pub global_enabled: bool,
    pub watched_controllers: HashSet<String>,
    /// `(controller_id, item_id)` pairs opted into continuous run.
    pub watched_items: HashSet<(String, String)>,
    pending_queue: Vec<ContinuousRunTrigger>,
}

impl ContinuousRunManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn toggle_global(&mut self) -> bool {
        self.global_enabled = !self.global_enabled;
        self.global_enabled
    }

    pub fn set_global(&mut self, enabled: bool) {
        self.global_enabled = enabled;
    }

    pub fn toggle_controller(&mut self, controller_id: &str) -> bool {
        if self.watched_controllers.remove(controller_id) {
            false
        } else {
            self.watched_controllers.insert(controller_id.to_string());
            true
        }
    }

    pub fn toggle_item(&mut self, controller_id: &str, item_id: &str) -> bool {
        let key = (controller_id.to_string(), item_id.to_string());
        if self.watched_items.remove(&key) {
            false
        } else {
            self.watched_items.insert(key);
            true
        }
    }

    pub fn is_item_watched(&self, controller_id: &str, item_id: &str) -> bool {
        self.global_enabled
            || self.watched_controllers.contains(controller_id)
            || self
                .watched_items
                .contains(&(controller_id.to_string(), item_id.to_string()))
    }

    pub fn is_controller_watched(&self, controller_id: &str) -> bool {
        self.global_enabled || self.watched_controllers.contains(controller_id)
    }

    pub fn has_any_watch(&self) -> bool {
        self.global_enabled
            || !self.watched_controllers.is_empty()
            || !self.watched_items.is_empty()
    }

    pub fn pending_count(&self) -> usize {
        self.pending_queue.len()
    }

    pub fn take_pending_triggers(&mut self) -> Vec<ContinuousRunTrigger> {
        std::mem::take(&mut self.pending_queue)
    }

    /// Evaluates active continuous watches when a workspace document at `saved_uri` is saved.
    /// Matching watched suites/items (or whole controllers if global/controller watch is active
    /// and a source file without direct test URI changed) are enqueued deduplicated and returned.
    pub fn on_file_saved(
        &mut self,
        saved_uri: &str,
        controllers: &[ExtTestControllerState],
    ) -> Vec<ContinuousRunTrigger> {
        if !self.has_any_watch() || saved_uri.trim().is_empty() {
            return Vec::new();
        }
        let mut by_ctrl: HashMap<String, Option<Vec<String>>> = HashMap::new();

        for ctrl in controllers {
            if ctrl.is_disposed {
                continue;
            }
            if self.global_enabled || self.watched_controllers.contains(&ctrl.id) {
                // Prefer scoping to tests directly in `saved_uri` if any exist; otherwise run controller.
                let mut direct_ids = Vec::new();
                collect_items_for_uri(&ctrl.items, saved_uri, &mut direct_ids);
                if direct_ids.is_empty() {
                    by_ctrl.insert(ctrl.id.clone(), None);
                } else {
                    by_ctrl.insert(ctrl.id.clone(), Some(direct_ids));
                }
                continue;
            }

            // Per-item/suite watches
            let watched_for_ctrl: Vec<&str> = self
                .watched_items
                .iter()
                .filter(|(cid, _)| cid == &ctrl.id)
                .map(|(_, iid)| iid.as_str())
                .collect();
            if watched_for_ctrl.is_empty() {
                continue;
            }
            let mut matched_ids = Vec::new();
            for iid in watched_for_ctrl {
                if let Some(item) = find_item_by_id(&ctrl.items, iid) {
                    // Re-run watched test/suite when its own URI or a descendant matches, OR when
                    // a non-test source file changes (dependency could affect watched test).
                    let any_test_owns_uri = subtree_has_uri(&ctrl.items, saved_uri);
                    if !any_test_owns_uri || subtree_has_uri(std::slice::from_ref(item), saved_uri)
                    {
                        matched_ids.push(iid.to_string());
                    }
                }
            }
            matched_ids.sort();
            matched_ids.dedup();
            if !matched_ids.is_empty() {
                by_ctrl.insert(ctrl.id.clone(), Some(matched_ids));
            }
        }

        let mut keys: Vec<String> = by_ctrl.keys().cloned().collect();
        keys.sort();
        let mut emitted = Vec::with_capacity(keys.len());
        for cid in keys {
            let include_item_ids = by_ctrl.remove(&cid).flatten().unwrap_or_default();
            let trigger = ContinuousRunTrigger {
                controller_id: cid,
                include_item_ids,
                reason_uri: saved_uri.to_string(),
            };
            // Deduplicate against already queued triggers for same controller + include list
            if let Some(existing) = self
                .pending_queue
                .iter_mut()
                .find(|t| t.controller_id == trigger.controller_id)
            {
                if existing.include_item_ids.is_empty() || trigger.include_item_ids.is_empty() {
                    existing.include_item_ids.clear();
                } else {
                    for id in &trigger.include_item_ids {
                        if !existing.include_item_ids.contains(id) {
                            existing.include_item_ids.push(id.clone());
                        }
                    }
                }
                existing.reason_uri = trigger.reason_uri.clone();
            } else {
                self.pending_queue.push(trigger.clone());
            }
            emitted.push(trigger);
        }
        emitted
    }
}

fn collect_items_for_uri(items: &[ExtTestItemState], uri: &str, out: &mut Vec<String>) {
    let mut stack: Vec<&ExtTestItemState> = items.iter().rev().collect();
    while let Some(item) = stack.pop() {
        if item
            .uri
            .as_deref()
            .is_some_and(|u| uris_refer_to_same_file(u, uri))
        {
            out.push(item.id.clone());
        } else {
            for child in item.children.iter().rev() {
                stack.push(child);
            }
        }
    }
}

fn find_item_by_id<'a>(items: &'a [ExtTestItemState], id: &str) -> Option<&'a ExtTestItemState> {
    let mut stack: Vec<&ExtTestItemState> = items.iter().rev().collect();
    while let Some(item) = stack.pop() {
        if item.id == id {
            return Some(item);
        }
        for child in item.children.iter().rev() {
            stack.push(child);
        }
    }
    None
}

fn subtree_has_uri(items: &[ExtTestItemState], uri: &str) -> bool {
    let mut stack: Vec<&ExtTestItemState> = items.iter().rev().collect();
    while let Some(item) = stack.pop() {
        if item
            .uri
            .as_deref()
            .is_some_and(|u| uris_refer_to_same_file(u, uri))
        {
            return true;
        }
        for child in item.children.iter().rev() {
            stack.push(child);
        }
    }
    false
}
