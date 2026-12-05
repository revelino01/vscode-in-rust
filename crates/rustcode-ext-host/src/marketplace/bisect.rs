//! Extension Bisect binary-search state machine (`Help: Start Extension Bisect`).
//!
//! Splits active extensions in half across steps (`Good`, `Bad`, `Can't Reproduce`, `Stop`),
//! persists cleanly across window reloads, and pinpoints the exact offending extension while
//! preserving the user's original disabled set for restoration on completion/stop.

use super::types::MarketplaceError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

const MAX_CANT_REPRODUCE_RETRIES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BisectResponse {
    /// The issue is **NOT** reproducing with the currently disabled extensions (culprit is inside disabled half).
    Good,
    /// The issue **IS** still reproducing (culprit is inside enabled suspect half).
    Bad,
    /// User could not determine whether the issue reproduces on this step.
    CantReproduce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BisectFinishReason {
    CulpritFound,
    AllGoodNoCulprit,
    BadEvenWithNone,
    NoExtensionsToTest,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum BisectState {
    Running,
    Finished {
        culprit: Option<String>,
        reason: BisectFinishReason,
    },
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BisectStepInfo {
    pub step: usize,
    pub estimated_remaining_steps: usize,
    pub suspect_count: usize,
    pub low: usize,
    pub high: usize,
    pub mid: usize,
    pub confirming_all_disabled: bool,
    pub disabled_for_step: Vec<String>,
    pub enabled_for_step: Vec<String>,
}

/// Persistent binary-search session over enabled extensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionBisectSession {
    /// Sorted deduplicated candidate extension IDs that were enabled when bisect started.
    pub candidates: Vec<String>,
    /// Extensions that were already disabled before bisect began (restored on stop/finish).
    pub original_disabled_ids: Vec<String>,
    /// Inclusive start of suspect slice `candidates[low..high]`.
    pub low: usize,
    /// Exclusive end of suspect slice `candidates[low..high]`.
    pub high: usize,
    /// Split index inside `(low, high)` (lower `[low..mid)` enabled, upper `[mid..high)` disabled).
    pub mid: usize,
    /// Whether the current step swapped enabled/disabled halves after a `CantReproduce` response.
    #[serde(default)]
    pub inverted_half: bool,
    /// When the binary search reaches a single suspect without ever having seen `Good`, we run
    /// one final confirmation step with ALL candidates disabled to distinguish culprit vs host bug.
    #[serde(default)]
    pub confirming_all_disabled: bool,
    #[serde(default)]
    pub ever_saw_good: bool,
    #[serde(default)]
    pub ever_saw_bad: bool,
    #[serde(default)]
    pub step: usize,
    #[serde(default)]
    pub cant_reproduce_count: usize,
    pub state: BisectState,
}

impl ExtensionBisectSession {
    /// Start a new Extension Bisect session over `enabled_extension_ids`.
    pub fn start(enabled_extension_ids: Vec<String>, original_disabled_ids: Vec<String>) -> Self {
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for id in enabled_extension_ids {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen.insert(trimmed.to_ascii_lowercase()) {
                candidates.push(trimmed.to_string());
            }
        }
        candidates.sort_by_key(|s| s.to_ascii_lowercase());

        let mut orig_disabled = original_disabled_ids;
        orig_disabled.sort_by_key(|s| s.to_ascii_lowercase());
        orig_disabled.dedup_by(|a, b| a.eq_ignore_ascii_case(b));

        let n = candidates.len();
        if n == 0 {
            return Self {
                candidates,
                original_disabled_ids: orig_disabled,
                low: 0,
                high: 0,
                mid: 0,
                inverted_half: false,
                confirming_all_disabled: false,
                ever_saw_good: false,
                ever_saw_bad: false,
                step: 0,
                cant_reproduce_count: 0,
                state: BisectState::Finished {
                    culprit: None,
                    reason: BisectFinishReason::NoExtensionsToTest,
                },
            };
        }

        if n == 1 {
            return Self {
                candidates,
                original_disabled_ids: orig_disabled,
                low: 0,
                high: 1,
                mid: 0,
                inverted_half: false,
                confirming_all_disabled: true,
                ever_saw_good: false,
                ever_saw_bad: false,
                step: 1,
                cant_reproduce_count: 0,
                state: BisectState::Running,
            };
        }

        let mid = n / 2;
        Self {
            candidates,
            original_disabled_ids: orig_disabled,
            low: 0,
            high: n,
            mid,
            inverted_half: false,
            confirming_all_disabled: false,
            ever_saw_good: false,
            ever_saw_bad: false,
            step: 1,
            cant_reproduce_count: 0,
            state: BisectState::Running,
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, BisectState::Running)
    }

    pub fn culprit(&self) -> Option<&str> {
        match &self.state {
            BisectState::Finished { culprit, .. } => culprit.as_deref(),
            _ => None,
        }
    }

    /// Return the temporary candidate IDs to disable for the current step (excluding
    /// `original_disabled_ids`, which remain disabled).
    pub fn step_disabled_candidates(&self) -> Vec<String> {
        if !self.is_running() {
            return Vec::new();
        }
        if self.confirming_all_disabled {
            return self.candidates.clone();
        }
        let mut disabled = Vec::new();
        for (idx, id) in self.candidates.iter().enumerate() {
            let in_lower = idx >= self.low && idx < self.mid;
            let in_upper = idx >= self.mid && idx < self.high;
            let should_disable = if self.inverted_half {
                in_lower
            } else {
                in_upper
            };
            // Disable extensions outside `[low..high)` if they were previously ruled guilty? No:
            // keep already-eliminated non-suspects disabled only if not needed, or disabled outside
            // the active suspect half so interactions are minimized.
            if should_disable || idx < self.low || idx >= self.high {
                disabled.push(id.clone());
            }
        }
        disabled
    }

    /// Return the full effective disabled list (`original_disabled_ids ∪ step_disabled_candidates`).
    pub fn effective_disabled_ids(&self) -> Vec<String> {
        let mut out = self.original_disabled_ids.clone();
        if self.is_running() {
            for id in self.step_disabled_candidates() {
                if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&id)) {
                    out.push(id);
                }
            }
        }
        out.sort_by_key(|s| s.to_ascii_lowercase());
        out
    }

    pub fn current_step_info(&self) -> Option<BisectStepInfo> {
        if !self.is_running() {
            return None;
        }
        let disabled = self.step_disabled_candidates();
        let disabled_low: HashSet<String> =
            disabled.iter().map(|s| s.to_ascii_lowercase()).collect();
        let enabled: Vec<String> = self
            .candidates
            .iter()
            .filter(|id| !disabled_low.contains(&id.to_ascii_lowercase()))
            .cloned()
            .collect();
        let suspect_count = self.high.saturating_sub(self.low);
        let remaining = if self.confirming_all_disabled {
            1
        } else if suspect_count <= 1 {
            0
        } else {
            (suspect_count as f64).log2().ceil() as usize
        };
        Some(BisectStepInfo {
            step: self.step,
            estimated_remaining_steps: remaining,
            suspect_count,
            low: self.low,
            high: self.high,
            mid: self.mid,
            confirming_all_disabled: self.confirming_all_disabled,
            disabled_for_step: disabled,
            enabled_for_step: enabled,
        })
    }

    /// Advance the binary search using the user's feedback (`Good`, `Bad`, `CantReproduce`).
    pub fn respond(&mut self, response: BisectResponse) -> &BisectState {
        if !self.is_running() {
            return &self.state;
        }

        if self.confirming_all_disabled {
            match response {
                BisectResponse::Good => {
                    self.ever_saw_good = true;
                    let culprit = self.candidates.get(self.low).cloned();
                    self.state = BisectState::Finished {
                        culprit,
                        reason: BisectFinishReason::CulpritFound,
                    };
                }
                BisectResponse::Bad => {
                    self.ever_saw_bad = true;
                    self.state = BisectState::Finished {
                        culprit: None,
                        reason: BisectFinishReason::BadEvenWithNone,
                    };
                }
                BisectResponse::CantReproduce => {
                    self.cant_reproduce_count += 1;
                    if self.cant_reproduce_count >= MAX_CANT_REPRODUCE_RETRIES {
                        self.state = BisectState::Finished {
                            culprit: None,
                            reason: BisectFinishReason::AllGoodNoCulprit,
                        };
                    } else {
                        self.step += 1;
                    }
                }
            }
            return &self.state;
        }

        match response {
            BisectResponse::Good => {
                self.ever_saw_good = true;
                self.cant_reproduce_count = 0;
                // Currently enabled suspect half is clean; narrow to the currently disabled half.
                if self.inverted_half {
                    self.high = self.mid;
                } else {
                    self.low = self.mid;
                }
                self.inverted_half = false;
            }
            BisectResponse::Bad => {
                self.ever_saw_bad = true;
                self.cant_reproduce_count = 0;
                // Bug still reproduces in currently enabled suspect half; narrow to it.
                if self.inverted_half {
                    self.low = self.mid;
                } else {
                    self.high = self.mid;
                }
                self.inverted_half = false;
            }
            BisectResponse::CantReproduce => {
                self.cant_reproduce_count += 1;
                if self.cant_reproduce_count >= MAX_CANT_REPRODUCE_RETRIES {
                    self.state = BisectState::Finished {
                        culprit: None,
                        reason: BisectFinishReason::AllGoodNoCulprit,
                    };
                    return &self.state;
                }
                // Flip the tested half so user can verify the complementary subset.
                self.inverted_half = !self.inverted_half;
                self.step += 1;
                return &self.state;
            }
        }

        let span = self.high.saturating_sub(self.low);
        if span <= 1 {
            if !self.ever_saw_good {
                // We narrowed to index 0 with only `Bad` answers — confirm bug goes away with ALL disabled.
                self.confirming_all_disabled = true;
                self.step += 1;
            } else {
                let culprit = self.candidates.get(self.low).cloned();
                self.state = BisectState::Finished {
                    culprit,
                    reason: BisectFinishReason::CulpritFound,
                };
            }
        } else {
            self.mid = self.low + span / 2;
            self.step += 1;
        }
        &self.state
    }

    /// Cancel the bisect session (caller restores `original_disabled_ids`).
    pub fn stop(&mut self) {
        self.state = BisectState::Stopped;
    }

    pub fn summary_message(&self) -> String {
        match &self.state {
            BisectState::Running => {
                if let Some(info) = self.current_step_info() {
                    if info.confirming_all_disabled {
                        format!(
                            "Bisect step {}: all {} extensions disabled — is the issue gone?",
                            info.step,
                            self.candidates.len()
                        )
                    } else {
                        format!(
                            "Bisect step {} (~{} left): testing {} enabled / {} disabled",
                            info.step,
                            info.estimated_remaining_steps,
                            info.enabled_for_step.len(),
                            info.disabled_for_step.len()
                        )
                    }
                } else {
                    "Extension Bisect running".to_string()
                }
            }
            BisectState::Finished {
                culprit: Some(id), ..
            } => format!("Extension Bisect identified culprit: {}", id),
            BisectState::Finished {
                culprit: None,
                reason,
            } => match reason {
                BisectFinishReason::BadEvenWithNone => {
                    "Issue persists with all extensions disabled (not caused by an extension)"
                        .to_string()
                }
                BisectFinishReason::NoExtensionsToTest => {
                    "No enabled extensions available to bisect".to_string()
                }
                BisectFinishReason::AllGoodNoCulprit => {
                    "Extension Bisect could not reproduce the issue".to_string()
                }
                BisectFinishReason::Cancelled => "Extension Bisect cancelled".to_string(),
                BisectFinishReason::CulpritFound => "Extension Bisect completed".to_string(),
            },
            BisectState::Stopped => "Extension Bisect stopped (extensions restored)".to_string(),
        }
    }

    /// Atomically persist bisect session state to disk across reloads.
    pub fn save_to_file(&self, path: &Path) -> Result<(), MarketplaceError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| MarketplaceError::Serialization(e.to_string()))?;
        let tmp = path.with_file_name(format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("bisect"),
            std::process::id()
        ));
        std::fs::write(&tmp, json.as_bytes())?;
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(path);
            if let Err(e) = std::fs::rename(&tmp, path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        }
        Ok(())
    }

    pub fn load_from_file(path: &Path) -> Result<Option<Self>, MarketplaceError> {
        match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw)
                .map(Some)
                .map_err(|e| MarketplaceError::Serialization(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bisect_pinpoints_every_possible_culprit_and_persists() {
        let all: Vec<String> = (0..7).map(|i| format!("pub.ext-{}", i)).collect();
        for target in &all {
            let mut session =
                ExtensionBisectSession::start(all.clone(), vec!["pub.already-off".to_string()]);
            let mut steps = 0;
            while session.is_running() {
                steps += 1;
                assert!(steps <= 6, "binary search over 7 items took too many steps");
                let info = session.current_step_info().unwrap();
                let target_enabled = info.enabled_for_step.contains(target);
                if target_enabled {
                    session.respond(BisectResponse::Bad);
                } else {
                    session.respond(BisectResponse::Good);
                }
            }
            assert_eq!(session.culprit(), Some(target.as_str()));
            assert_eq!(session.original_disabled_ids, vec!["pub.already-off"]);
        }

        // Bug persists even with all extensions disabled -> BadEvenWithNone
        let mut host_bug = ExtensionBisectSession::start(all.clone(), Vec::new());
        while host_bug.is_running() {
            host_bug.respond(BisectResponse::Bad);
        }
        assert_eq!(
            host_bug.state,
            BisectState::Finished {
                culprit: None,
                reason: BisectFinishReason::BadEvenWithNone
            }
        );

        // CantReproduce inverts half, then terminates cleanly after retries
        let mut flaky = ExtensionBisectSession::start(all.clone(), Vec::new());
        let first_disabled = flaky.step_disabled_candidates();
        flaky.respond(BisectResponse::CantReproduce);
        assert!(flaky.is_running());
        assert_ne!(flaky.step_disabled_candidates(), first_disabled);
        flaky.respond(BisectResponse::CantReproduce);
        flaky.respond(BisectResponse::CantReproduce);
        assert_eq!(
            flaky.state,
            BisectState::Finished {
                culprit: None,
                reason: BisectFinishReason::AllGoodNoCulprit
            }
        );

        // Persistence across reload
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".bisect.json");
        let mut persist = ExtensionBisectSession::start(all, vec!["pub.off".to_string()]);
        persist.respond(BisectResponse::Good);
        persist.save_to_file(&path).unwrap();
        let reloaded = ExtensionBisectSession::load_from_file(&path).unwrap().unwrap();
        assert_eq!(reloaded, persist);
    }
}
