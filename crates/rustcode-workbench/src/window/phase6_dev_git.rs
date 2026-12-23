//! Phase 6 live workbench wiring (M6.1, M6.2 & M6.3):
//! - M6.1: Spec-compliant LSP 3.17 wiring (`workspace/configuration`, `client/registerCapability`,
//!   `window/workDoneProgress/create`, `workspace/applyEdit`, `window/showMessageRequest`,
//!   `workspace/*/refresh`, `didSave`, incremental `didChange`, `$/cancelRequest`, `$/progress`,
//!   `window/{show,log}Message`, `foldingRange`, `selectionRange`, `documentHighlight`,
//!   `linkedEditingRange`, `documentColor`, `rangeFormatting`, `onTypeFormatting`, pull
//!   diagnostics, `completionItem/resolve`, `codeAction/resolve`, `didChangeConfiguration`,
//!   `didChangeWatchedFiles`, `executeCommand`, file ops, server `stderr` -> Output channel,
//!   offline `BuiltinLanguageService` fallback for TS/JS/HTML/CSS/JSON/Markdown/Emmet, Hierarchy
//!   lazy-expand + `PeekHierarchyWidget`, Refactor Preview annotations/checkboxes, Problems panel
//!   actions).
//! - M6.2: Full DAP & `js-debug` wiring (reverse requests `runInTerminal` -> real Integrated
//!   Terminal & `startDebugging` -> child session, adapter `stderr` -> Debug Console,
//!   `preLaunchTask`/`postDebugTask`, `compounds`, `inputs` via QuickInput prompts, multi-root
//!   `launch.json`, `launch_dap_for_config` (`js-debug` + Node Inspector CDP<->DAP bridge), Watch,
//!   all Breakpoint types, editable Variables (`setVariable`), multi-thread/multi-session Call
//!   Stack (`restartFrame`), interactive Debug Console (`completions`), hover evaluation, inline
//!   debug values, Disassembly & Memory views).
//! - M6.3: Full Git ops & Editable 3-Way Merge Editor (`push`/`pull`/`fetch`/`sync`/`publish`/
//!   `clone`/remotes/`GIT_ASKPASS` credential prompt via QuickInput password box, `commit --amend`/
//!   `--signoff`/GPG/`--no-verify`/Undo Last Commit, `merge`/`rebase`/`cherry-pick`/`revert`/
//!   `reset`/`bisect`, partial hunk/line stage/unstage, confirmed tracked/untracked discard,
//!   multi-repo `discover_repos`, submodules, worktrees, Commit Graph / Incoming-Outgoing, Status
//!   Bar Git Sync ahead/behind, Editor Git gutter diff bars & `GutterDiffPeekView`, editable 3-Way
//!   `MergeEditorView`).

use super::*;
use crate::debug::views::compute_inline_debug_values;
use crate::debug::{DapBridgeEvent, DebugExtendedAction};
use crate::hierarchy::{HierarchyLazyLoadRequest, HierarchyMode, PeekHierarchyAction};
use crate::problems::ProblemsAction;
use crate::scm::gutter_peek::GutterDiffPeekAction;
use crate::scm::ScmExtendedAction;
use rustcode_editor::view::GitGutterChangeKind as EditorGitChangeKind;
use rustcode_editor::{
    DecorationAttachmentStyle, DecorationTypeOptions, EditorDecorationItem, EditorView,
    LspFoldingRange, Position, Range,
};
use rustcode_ext_host::window::NotificationSeverity;
use rustcode_platform::render::Rgba;
use rustcode_protocols::dap::{
    js_debug::{launch_dap_for_config, JsDebugSearchOptions},
    DapClient, DisassembleArguments, LaunchConfiguration, LaunchInput, LaunchRequestKind,
    LaunchVariableContext,
};
use rustcode_protocols::git::{
    GitAskPassCredentials, GitCloneOptions, GitError, GitFetchOptions, GitGutterChangeKind,
    GitMergeOptions, GitPullOptions, GitPushOptions, GitRebaseOptions, GitResetMode,
};
use rustcode_protocols::lsp::{
    ApplyWorkspaceEditResponse, DocumentHighlight, DocumentHighlightKind, FileChangeType,
    FileCreate, FileDelete, FileEvent, FileRename, LspClient, LspPosition, LspRange,
    LspRefreshKind, MessageType, WorkDoneProgressValue, WorkspaceEdit,
};
use serde_json::{json, Value};
use std::collections::hash_map::DefaultHasher;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

/// Dedicated decoration key for inline debug values (never collides with LSP `inlay_hints`).
pub(super) const DEBUG_INLINE_VALUES_DECORATION_KEY: &str = "debug.inlineValues";
/// Dedicated decoration key for LSP `textDocument/documentHighlight` occurrences.
pub(super) const LSP_DOCUMENT_HIGHLIGHTS_DECORATION_KEY: &str = "lsp.documentHighlights";

/// Id of RustCode's own Output channel.
pub(crate) const MAIN_OUTPUT_CHANNEL_ID: &str = "rustcode.main";

/// Server -> Client LSP events queued from background JSON-RPC callbacks onto the UI thread.
pub(super) enum PendingLspServerEvent {
    ApplyEdit {
        label: Option<String>,
        edit: WorkspaceEdit,
    },
    Progress {
        language_id: String,
        token: String,
        value: WorkDoneProgressValue,
    },
    ShowMessage {
        language_id: String,
        typ: MessageType,
        message: String,
    },
    LogMessage {
        language_id: String,
        typ: MessageType,
        message: String,
    },
    Stderr {
        language_id: String,
        line: String,
    },
    /// A language server is starting, started, or failed to start.
    Lifecycle {
        language_id: String,
        message: String,
    },
    Refresh {
        language_id: String,
        kind: LspRefreshKind,
    },
    FoldingRanges {
        uri: String,
        ranges: Vec<rustcode_protocols::lsp::FoldingRange>,
    },
    LinkedEditing {
        uri: String,
        ranges: Vec<LspRange>,
    },
    DocumentHighlights {
        uri: String,
        highlights: Vec<DocumentHighlight>,
    },
    WorkspaceSymbols {
        symbols: Vec<rustcode_protocols::lsp::SymbolInformation>,
    },
    HierarchyChildren {
        path: Vec<usize>,
        mode: HierarchyMode,
        incoming: Vec<CallHierarchyIncomingCall>,
        outgoing: Vec<CallHierarchyOutgoingCall>,
        types: Vec<TypeHierarchyItem>,
        for_peek: bool,
    },
    PeekCallHierarchy {
        anchor_line: usize,
        mode: HierarchyMode,
        root: Option<CallHierarchyItem>,
        incoming: Vec<CallHierarchyIncomingCall>,
        outgoing: Vec<CallHierarchyOutgoingCall>,
    },
    PeekTypeHierarchy {
        anchor_line: usize,
        mode: HierarchyMode,
        root: Option<TypeHierarchyItem>,
        relatives: Vec<TypeHierarchyItem>,
    },
}

/// Async DAP results (Disassembly, Memory, Hover eval, Console completions, Watch results,
/// child variable expansion) queued back to the UI thread.
pub(super) enum PendingDapAsyncResult {
    HoverEval {
        expression: String,
        anchor: rustcode_platform::render::Point,
        body: rustcode_protocols::dap::EvaluateResponseBody,
    },
    WatchEval {
        id: u64,
        result: Result<rustcode_protocols::dap::EvaluateResponseBody, String>,
    },
    ConsoleCompletions {
        items: Vec<rustcode_protocols::dap::DapCompletionItem>,
    },
    Disassembly {
        memory_reference: String,
        instructions: Vec<rustcode_protocols::dap::DisassembledInstruction>,
    },
    MemoryRead {
        memory_reference: String,
        response: rustcode_protocols::dap::ReadMemoryResponseBody,
    },
    ChildVariables {
        variables_reference: u32,
        variables: Vec<Variable>,
    },
}

/// Pending Git operation waiting for `GIT_ASKPASS` credentials from the QuickInput password box.
#[derive(Debug, Clone)]
pub(super) enum PendingGitCredentialOp {
    Push,
    Pull { rebase: bool },
    Fetch,
    Sync { rebase: bool },
    Publish,
    Clone { url: String, dest: PathBuf },
}

/// Pending DAP launch waiting on `${input:...}` prompt answers from QuickInput.
#[derive(Debug, Clone)]
pub(super) struct PendingDapInputLaunch {
    pub config: LaunchConfiguration,
    pub remaining_inputs: Vec<LaunchInput>,
    pub resolved_inputs: HashMap<String, String>,
    pub post_debug_task: Option<String>,
}

/// Palette display titles for Phase 6 commands.
pub(super) fn phase6_command_title(command_id: &str) -> Option<&'static str> {
    Some(match command_id {
        "git.push" => "Git: Push",
        "git.pushForce" => "Git: Push (Force with Lease)",
        "git.pull" => "Git: Pull",
        "git.pullRebase" => "Git: Pull (Rebase)",
        "git.fetch" => "Git: Fetch",
        "git.sync" => "Git: Sync",
        "git.publish" => "Git: Publish Branch",
        "git.clone" => "Git: Clone",
        "git.addRemote" => "Git: Add Remote",
        "git.removeRemote" => "Git: Remove Remote",
        "git.undoCommit" => "Git: Undo Last Commit",
        "git.merge" => "Git: Merge Branch...",
        "git.mergeAbort" => "Git: Abort Merge",
        "git.rebase" => "Git: Rebase Branch...",
        "git.rebaseAbort" => "Git: Abort Rebase",
        "git.rebaseContinue" => "Git: Continue Rebase",
        "git.cherryPick" => "Git: Cherry Pick...",
        "git.revertCommit" => "Git: Revert Commit...",
        "git.reset" => "Git: Reset...",
        "git.bisectStart" => "Git: Start Bisect",
        "git.bisectGood" => "Git: Bisect Good",
        "git.bisectBad" => "Git: Bisect Bad",
        "git.bisectReset" => "Git: Bisect Reset",
        "git.stageSelectedRanges" => "Git: Stage Selected Ranges",
        "git.unstageSelectedRanges" => "Git: Unstage Selected Ranges",
        "git.submoduleUpdate" => "Git: Update Submodules",
        "git.addWorktree" => "Git: Create Worktree...",
        "git.openGutterDiffPeek" => "Git: Peek Inline Diff Change",
        "git.enterCredentials" => "Git: Enter Remote Credentials (GIT_ASKPASS)",
        "merge-conflict.toggleBase" => "Merge Editor: Toggle Base View",
        "merge-conflict.compareWithBase" => "Merge Editor: Toggle Compare with Base",
        "merge-conflict.resetConflict" => "Merge Editor: Reset Conflict",
        "workbench.action.debug.openDisassembly" => "Debug: Open Disassembly View",
        "workbench.action.debug.openMemoryView" => "Debug: View Binary Data (Memory)",
        "workbench.action.debug.restartFrame" => "Debug: Restart Frame",
        "editor.action.documentHighlights" => "LSP: Highlight Symbol Occurrences",
        "editor.action.linkedEditing" => "Start Linked Editing",
        "editor.action.pullDiagnostics" => "LSP: Pull Document Diagnostics",
        "workbench.actions.view.toggleProblemsViewMode" => "Problems: Toggle Tree/Table View",
        _ => return None,
    })
}

pub(super) const PHASE6_COMMAND_IDS: &[&str] = &[
    "git.push",
    "git.pushForce",
    "git.pull",
    "git.pullRebase",
    "git.fetch",
    "git.sync",
    "git.publish",
    "git.clone",
    "git.addRemote",
    "git.removeRemote",
    "git.undoCommit",
    "git.merge",
    "git.mergeAbort",
    "git.rebase",
    "git.rebaseAbort",
    "git.rebaseContinue",
    "git.cherryPick",
    "git.revertCommit",
    "git.reset",
    "git.bisectStart",
    "git.bisectGood",
    "git.bisectBad",
    "git.bisectReset",
    "git.stageSelectedRanges",
    "git.unstageSelectedRanges",
    "git.submoduleUpdate",
    "git.addWorktree",
    "git.openGutterDiffPeek",
    "git.enterCredentials",
    "merge-conflict.toggleBase",
    "merge-conflict.compareWithBase",
    "merge-conflict.resetConflict",
    "workbench.action.debug.openDisassembly",
    "workbench.action.debug.openMemoryView",
    "workbench.action.debug.restartFrame",
    "editor.action.documentHighlights",
    "editor.action.linkedEditing",
    "editor.action.pullDiagnostics",
    "workbench.actions.view.toggleProblemsViewMode",
];

impl WorkbenchWindow {
    // ── M6.1 LSP 3.17 Server->Client Handlers & Offline Builtin Language Service ─

    /// Wire ALL LSP 3.17 Server->Client request/notification/stderr handlers onto `client`
    /// (`workspace/configuration`, `workspace/applyEdit`, `window/showMessageRequest`,
    /// `workspace/*/refresh`, `$/progress`, `window/{show,log}Message`, `stderr` -> Output).
    pub fn wire_lsp_client_handlers(&mut self, language_id: &str, client: &Arc<LspClient>) {
        let ptr_key = Arc::as_ptr(client) as usize;
        if !self.wired_lsp_clients.insert(ptr_key) {
            return;
        }
        let lang = language_id.to_string();
        let config_clone = self.config.clone();
        client.set_configuration_provider(move |params| {
            params
                .items
                .iter()
                .map(|item| {
                    let scope_path = item
                        .scope_uri
                        .as_deref()
                        .map(rustcode_platform::file_uri_to_path);
                    match item.section.as_deref() {
                        Some(section) if !section.trim().is_empty() => config_clone
                            .get_value_for_resource(section, scope_path.as_deref())
                            .unwrap_or(Value::Null),
                        _ => config_clone.get_merged_for_resource(scope_path.as_deref()),
                    }
                })
                .collect()
        });

        let queue_apply = Arc::clone(&self.pending_lsp_server_events);
        let wake_apply = self.wake_callback.clone();
        client.on_apply_edit(move |params| {
            queue_apply.lock().push(PendingLspServerEvent::ApplyEdit {
                label: params.label.clone(),
                edit: params.edit.clone(),
            });
            if let Some(cb) = &wake_apply {
                cb();
            }
            ApplyWorkspaceEditResponse {
                applied: true,
                failure_reason: None,
                failed_change: None,
            }
        });

        let queue_msg_req = Arc::clone(&self.pending_lsp_server_events);
        let lang_req = lang.clone();
        client.on_show_message_request(move |params| {
            queue_msg_req
                .lock()
                .push(PendingLspServerEvent::ShowMessage {
                    language_id: lang_req.clone(),
                    typ: params.typ,
                    message: params.message.clone(),
                });
            params.actions.as_ref().and_then(|a| a.first().cloned())
        });

        let queue_refresh = Arc::clone(&self.pending_lsp_server_events);
        let lang_ref = lang.clone();
        let wake_ref = self.wake_callback.clone();
        client.on_refresh(move |kind| {
            queue_refresh.lock().push(PendingLspServerEvent::Refresh {
                language_id: lang_ref.clone(),
                kind,
            });
            if let Some(cb) = &wake_ref {
                cb();
            }
        });

        let queue_prog = Arc::clone(&self.pending_lsp_server_events);
        let lang_prog = lang.clone();
        let wake_prog = self.wake_callback.clone();
        client.on_progress(move |params| {
            let token_str = match &params.token {
                rustcode_protocols::lsp::ProgressToken::Integer(n) => n.to_string(),
                rustcode_protocols::lsp::ProgressToken::String(s) => s.clone(),
            };
            queue_prog.lock().push(PendingLspServerEvent::Progress {
                language_id: lang_prog.clone(),
                token: token_str,
                value: params.value.clone(),
            });
            if let Some(cb) = &wake_prog {
                cb();
            }
        });

        let queue_show = Arc::clone(&self.pending_lsp_server_events);
        let lang_show = lang.clone();
        client.on_show_message(move |params| {
            queue_show.lock().push(PendingLspServerEvent::ShowMessage {
                language_id: lang_show.clone(),
                typ: params.typ,
                message: params.message.clone(),
            });
        });

        let queue_log = Arc::clone(&self.pending_lsp_server_events);
        let lang_log = lang.clone();
        client.on_log_message(move |params| {
            queue_log.lock().push(PendingLspServerEvent::LogMessage {
                language_id: lang_log.clone(),
                typ: params.typ,
                message: params.message.clone(),
            });
        });

        let queue_stderr = Arc::clone(&self.pending_lsp_server_events);
        // Lines the server wrote before these handlers were wired (startup errors).
        queue_stderr
            .lock()
            .extend(client.recent_stderr().into_iter().map(|line| {
                PendingLspServerEvent::Stderr {
                    language_id: lang.clone(),
                    line,
                }
            }));
        let lang_err = lang;
        client.on_stderr(move |line| {
            queue_stderr.lock().push(PendingLspServerEvent::Stderr {
                language_id: lang_err.clone(),
                line: line.to_string(),
            });
        });
    }

    /// The Output channel of the language server for `language_id`, created on first use, named
    /// like VS Code's ("Rust Language Server").
    pub(super) fn ensure_lsp_output_channel(&mut self, language_id: &str) -> String {
        let ch_id = format!("lsp:{language_id}");
        let name = format!(
            "{} Language Server",
            crate::statusbar::pickers::language_display_name(language_id)
        );
        self.view.output_panel.ensure_channel(&ch_id, &name);
        ch_id
    }

    /// Append a line to RustCode's own Output channel ("RustCode").
    pub(super) fn log_to_main_channel(&mut self, message: &str) {
        self.view
            .output_panel
            .ensure_channel(MAIN_OUTPUT_CHANNEL_ID, "RustCode");
        self.view
            .output_panel
            .append_line(MAIN_OUTPUT_CHANNEL_ID, message);
    }

    /// Ensure every currently attached LSP client in `language_bridge.lsp_manager` has our live
    /// Server->Client handlers wired.
    pub(super) fn wire_all_attached_lsp_clients(&mut self) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let langs: HashSet<String> = self
            .tracked_documents
            .values()
            .map(|(lang, _)| lang.clone())
            .collect();
        for lang in langs {
            if let Some(client) = bridge.lsp_manager.get_client(&lang) {
                self.wire_lsp_client_handlers(&lang, &client);
            }
        }
    }

    /// Drain queued LSP 3.17 Server->Client events (`workspace/applyEdit`, `$/progress`,
    /// `window/{show,log}Message`, server `stderr`, `workspace/*/refresh`, `foldingRange`,
    /// `linkedEditingRange`, `workspace/symbol`, lazy Hierarchy children & Peek Hierarchy).
    pub(super) fn drain_lsp_server_events(&mut self) -> bool {
        let events: Vec<PendingLspServerEvent> = {
            let mut guard = self.pending_lsp_server_events.lock();
            std::mem::take(&mut *guard)
        };
        if events.is_empty() {
            return false;
        }
        for ev in events {
            match ev {
                PendingLspServerEvent::ApplyEdit { label, edit } => {
                    let title = label.unwrap_or_else(|| "LSP Apply Edit".to_string());
                    self.apply_workspace_edit_with_undo(title, &edit);
                }
                PendingLspServerEvent::Progress {
                    language_id,
                    token,
                    value,
                } => {
                    let notif_id = format!("builtin:lsp.progress:{language_id}:{token}");
                    let status_id = format!("workbench.status.lspProgress.{language_id}");
                    match value {
                        WorkDoneProgressValue::Begin(begin) => {
                            let msg = begin
                                .message
                                .as_deref()
                                .map(|m| format!("{}: {m}", begin.title))
                                .unwrap_or_else(|| begin.title.clone());
                            self.view.notifications.push_builtin_toast_with_source(
                                &notif_id,
                                NotificationSeverity::Info,
                                &msg,
                                None,
                                Some(&format!("LSP ({language_id})")),
                                &[],
                            );
                            self.view.notifications.set_progress(
                                &notif_id,
                                begin.percentage.map(|p| (p as f32 / 100.0).clamp(0.0, 1.0)),
                            );
                            self.view.status_bar.model.set_item(StatusBarItem {
                                id: status_id,
                                text: format!("$(sync~spin) {msg}"),
                                tooltip: Some(format!("Language Server ({language_id}): {msg}")),
                                command: None,
                                alignment: StatusBarAlignment::Left,
                                priority: 50,
                            });
                        }
                        WorkDoneProgressValue::Report(report) => {
                            let frac = report.percentage.map(|p| (p as f32 / 100.0).clamp(0.0, 1.0));
                            self.view.notifications.set_progress(&notif_id, frac);
                            if let Some(m) = report.message {
                                self.view.status_bar.model.set_item(StatusBarItem {
                                    id: status_id,
                                    text: format!("$(sync~spin) {m}"),
                                    tooltip: Some(format!("Language Server ({language_id}): {m}")),
                                    command: None,
                                    alignment: StatusBarAlignment::Left,
                                    priority: 50,
                                });
                            }
                        }
                        WorkDoneProgressValue::End(_) => {
                            self.view.notifications.dismiss_local(&notif_id);
                            self.view.status_bar.model.remove_item(&status_id);
                        }
                    }
                }
                PendingLspServerEvent::ShowMessage {
                    language_id,
                    typ,
                    message,
                } => {
                    let sev = match typ {
                        MessageType::Error => NotificationSeverity::Error,
                        MessageType::Warning => NotificationSeverity::Warning,
                        _ => NotificationSeverity::Info,
                    };
                    let id = format!(
                        "builtin:lsp.msg:{language_id}:{}",
                        self.view.notifications.history_count()
                    );
                    self.view.notifications.push_builtin_toast_with_source(
                        &id,
                        sev,
                        &message,
                        None,
                        Some(&format!("LSP ({language_id})")),
                        &[],
                    );
                    let ch_id = self.ensure_lsp_output_channel(&language_id);
                    self.view.output_panel.append_line(&ch_id, &message);
                }
                PendingLspServerEvent::LogMessage {
                    language_id,
                    typ,
                    message,
                } => {
                    let prefix = match typ {
                        MessageType::Error => "[Error] ",
                        MessageType::Warning => "[Warn] ",
                        MessageType::Info => "[Info] ",
                        MessageType::Log => "[Log] ",
                        MessageType::Debug => "[Debug] ",
                    };
                    let ch_id = self.ensure_lsp_output_channel(&language_id);
                    self.view
                        .output_panel
                        .append_line(&ch_id, &format!("{prefix}{message}"));
                }
                PendingLspServerEvent::Lifecycle {
                    language_id,
                    message,
                } => {
                    let ch_id = self.ensure_lsp_output_channel(&language_id);
                    self.view.output_panel.append_line(&ch_id, &message);
                    self.log_to_main_channel(&message);
                }
                PendingLspServerEvent::Stderr { language_id, line } => {
                    let ch_id = self.ensure_lsp_output_channel(&language_id);
                    self.view
                        .output_panel
                        .append_line(&ch_id, &format!("[stderr] {line}"));
                }
                PendingLspServerEvent::Refresh { language_id, kind } => {
                    let docs: Vec<(String, u32)> = self
                        .view
                        .editor_area
                        .editors
                        .iter()
                        .filter_map(|(u, ed)| {
                            let l = ed.document.as_ref()?.read().language_id.clone();
                            (l == language_id)
                                .then(|| (u.clone(), ed.buffer.read().line_count().max(1) as u32))
                        })
                        .collect();
                    for (uri, lines) in docs {
                        match kind {
                            LspRefreshKind::FoldingRange => {
                                self.trigger_lsp_folding_ranges(&uri, &language_id);
                            }
                            LspRefreshKind::Diagnostic => {
                                self.trigger_pull_diagnostics(&uri, &language_id);
                            }
                            _ => {
                                self.trigger_document_annotations(&uri, &language_id, lines);
                            }
                        }
                    }
                }
                PendingLspServerEvent::FoldingRanges { uri, ranges } => {
                    let converted: Vec<LspFoldingRange> = ranges
                        .into_iter()
                        .map(|r| LspFoldingRange {
                            start_line: r.start_line as usize,
                            start_character: r.start_character.map(|c| c as usize),
                            end_line: r.end_line as usize,
                            end_character: r.end_character.map(|c| c as usize),
                            kind: r.kind,
                            collapsed_text: r.collapsed_text,
                        })
                        .collect();
                    self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                        ed.set_lsp_folding_ranges(converted.clone());
                    });
                }
                PendingLspServerEvent::LinkedEditing { uri, ranges } => {
                    let ed_ranges: Vec<Range> = ranges
                        .into_iter()
                        .map(|r| {
                            Range::new(
                                Position::new(r.start.line as usize, r.start.character as usize),
                                Position::new(r.end.line as usize, r.end.character as usize),
                            )
                        })
                        .collect();
                    self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                        ed.set_linked_editing_ranges(ed_ranges.clone());
                    });
                }
                PendingLspServerEvent::DocumentHighlights { uri, highlights } => {
                    self.apply_document_highlights(&uri, highlights);
                }
                PendingLspServerEvent::WorkspaceSymbols { symbols } => {
                    self.cached_lsp_workspace_symbols = symbols;
                    if self.view.is_command_palette_open {
                        let items = self.build_live_quick_open_items();
                        if let Some(palette) = &mut self.view.command_palette {
                            palette.model.set_items(items);
                        }
                    }
                }
                PendingLspServerEvent::HierarchyChildren {
                    path,
                    mode,
                    incoming,
                    outgoing,
                    types,
                    for_peek,
                } => {
                    let target = if for_peek {
                        &mut self.view.peek_hierarchy.tree
                    } else {
                        &mut self.view.hierarchy_view
                    };
                    match mode {
                        HierarchyMode::CallIncoming => {
                            target.apply_call_incoming_children(&path, incoming);
                        }
                        HierarchyMode::CallOutgoing => {
                            target.apply_call_outgoing_children(&path, outgoing);
                        }
                        HierarchyMode::TypeSupertypes | HierarchyMode::TypeSubtypes => {
                            target.apply_type_children(&path, types);
                        }
                    }
                }
                PendingLspServerEvent::PeekCallHierarchy {
                    anchor_line,
                    mode,
                    root,
                    incoming,
                    outgoing,
                } => {
                    if let Some(root_item) = root {
                        self.seed_peek_hierarchy_preview(&root_item.uri);
                        if matches!(mode, HierarchyMode::CallOutgoing) {
                            self.view
                                .peek_hierarchy
                                .open_call_outgoing(anchor_line, root_item, outgoing);
                        } else {
                            self.view
                                .peek_hierarchy
                                .open_call_incoming(anchor_line, root_item, incoming);
                        }
                    }
                }
                PendingLspServerEvent::PeekTypeHierarchy {
                    anchor_line,
                    mode,
                    root,
                    relatives,
                } => {
                    if let Some(root_item) = root {
                        self.seed_peek_hierarchy_preview(&root_item.uri);
                        self.view
                            .peek_hierarchy
                            .open_type_hierarchy(anchor_line, mode, root_item, relatives);
                    }
                }
            }
        }
        true
    }

    /// Apply LSP `textDocument/documentHighlight` results as editor decorations under
    /// `"lsp.documentHighlights"` (styling Read/Text vs Write highlights distinctly).
    pub(super) fn apply_document_highlights(
        &mut self,
        uri: &str,
        highlights: Vec<DocumentHighlight>,
    ) {
        let items: Vec<EditorDecorationItem> = highlights
            .into_iter()
            .map(|h| {
                let is_write = matches!(h.kind, Some(DocumentHighlightKind::Write));
                let bg = if is_write {
                    Rgba::new(0.055, 0.388, 0.612, 0.36)
                } else {
                    Rgba::new(0.35, 0.35, 0.35, 0.35)
                };
                let border = if is_write {
                    Some(Rgba::new(0.22, 0.56, 0.85, 0.65))
                } else {
                    None
                };
                EditorDecorationItem {
                    range: Range::new(
                        Position::new(h.range.start.line as usize, h.range.start.character as usize),
                        Position::new(h.range.end.line as usize, h.range.end.character as usize),
                    ),
                    hover_message: None,
                    render_options_override: Some(DecorationTypeOptions {
                        background_color: Some(bg),
                        border_color: border,
                        border_width: if border.is_some() { 1.0 } else { 0.0 },
                        overview_ruler_color: Some(bg),
                        overview_ruler_lane: Some(2),
                        ..Default::default()
                    }),
                }
            })
            .collect();
        self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
            ed.set_decoration_type(
                LSP_DOCUMENT_HIGHLIGHTS_DECORATION_KEY,
                DecorationTypeOptions {
                    background_color: Some(Rgba::new(0.35, 0.35, 0.35, 0.35)),
                    ..Default::default()
                },
            );
            ed.set_decorations(LSP_DOCUMENT_HIGHLIGHTS_DECORATION_KEY, items.clone());
        });
    }

    /// Run built-in offline language intelligence (TS/JS, HTML, CSS, JSON, Markdown, Emmet) on
    /// `uri` whenever no external LSP server is running for that language!
    pub fn refresh_builtin_language_intel_for_uri(&mut self, uri: &str) {
        let Some((lang_id, text)) = self
            .view
            .editor_area
            .any_editor_for_uri(uri)
            .filter(|ed| !ed.is_large_file())
            .and_then(|ed| {
                let l = ed
                    .document
                    .as_ref()
                    .map(|d| d.read().language_id.clone())
                    .unwrap_or_else(|| "plaintext".to_string());
                if !rustcode_protocols::lsp::BuiltinLanguageService::supports_language(&l) {
                    return None;
                }
                Some((l, ed.text()))
            })
        else {
            return;
        };
        let has_external_lsp = self
            .language_bridge
            .as_ref()
            .and_then(|b| b.lsp_manager.get_client(&lang_id))
            .is_some_and(|c| c.is_running());
        self.builtin_languages.open_document(uri, &lang_id, &text);

        // Colour decorators (`editor.colorDecorators`) for CSS, SCSS, Less and HTML.
        let decorators: Vec<(Position, [u8; 4])> = if self
            .config
            .get::<bool>("editor.colorDecorators")
            .unwrap_or(true)
        {
            let to_byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            self.builtin_languages
                .document_colors_for_text(&lang_id, &text)
                .into_iter()
                .map(|c| {
                    (
                        Position::new(
                            c.range.start.line as usize,
                            c.range.start.character as usize,
                        ),
                        [
                            to_byte(c.color.red),
                            to_byte(c.color.green),
                            to_byte(c.color.blue),
                            to_byte(c.color.alpha),
                        ],
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
            if ed.color_decorators() != decorators {
                ed.set_color_decorators(decorators.clone());
            }
        });

        if has_external_lsp {
            return;
        }

        // 1. Offline diagnostics (JSON/JSONC/TS/JS/HTML/CSS/Markdown)
        let diags = self
            .builtin_languages
            .diagnostics_for_text(uri, &lang_id, &text);
        let editor_diags: Vec<rustcode_editor::viewmodel::EditorDiagnostic> = diags
            .iter()
            .map(crate::problems::lsp_diagnostic_to_editor)
            .collect();
        self.view.update_problems(uri, editor_diags.clone());
        self.sync_explorer_diagnostics_for_uri(uri, &editor_diags);

        // 2. Offline folding ranges
        let folds = self.builtin_languages.folding_ranges_for_text(&lang_id, &text);
        if !folds.is_empty() {
            let converted: Vec<LspFoldingRange> = folds
                .into_iter()
                .map(|r| LspFoldingRange {
                    start_line: r.start_line as usize,
                    start_character: r.start_character.map(|c| c as usize),
                    end_line: r.end_line as usize,
                    end_character: r.end_character.map(|c| c as usize),
                    kind: r.kind,
                    collapsed_text: r.collapsed_text,
                })
                .collect();
            self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
                ed.set_lsp_folding_ranges(converted.clone());
            });
        }

        // 3. Offline document links
        let links = self.builtin_languages.document_links_for_text(&lang_id, &text);
        if !links.is_empty() {
            let ed_links: Vec<EditorDocumentLink> = links
                .into_iter()
                .filter_map(|l| {
                    Some(EditorDocumentLink {
                        range: Range::new(
                            Position::new(l.range.start.line as usize, l.range.start.character as usize),
                            Position::new(l.range.end.line as usize, l.range.end.character as usize),
                        ),
                        target: l.target?,
                        tooltip: l.tooltip,
                    })
                })
                .collect();
            self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
                ed.set_document_links(ed_links.clone());
            });
        }
    }

    /// Provide offline built-in completions (including Emmet for HTML/CSS/JSX!) into `EditorView`
    /// when no external LSP server is running for the active document.
    pub(super) fn trigger_builtin_completions_fallback(
        &mut self,
        uri: &str,
        lang_id: &str,
        pos: Position,
        trigger_char: Option<char>,
    ) {
        if !rustcode_protocols::lsp::BuiltinLanguageService::supports_language(lang_id) {
            return;
        }
        let has_external_lsp = self
            .language_bridge
            .as_ref()
            .and_then(|b| b.lsp_manager.get_client(lang_id))
            .is_some_and(|c| c.is_running());
        if has_external_lsp {
            return;
        }
        let Some(text) = self
            .view
            .editor_area
            .any_editor_for_uri(uri)
            .filter(|ed| !ed.is_large_file())
            .map(EditorView::text)
        else {
            return;
        };
        let items = self.builtin_languages.completions_for_text(
            uri,
            lang_id,
            &text,
            LspPosition::new(pos.line as u32, pos.column as u32),
        );
        if !items.is_empty() {
            let converted: Vec<CompletionItem> = items
                .into_iter()
                .map(Self::convert_lsp_completion_item)
                .collect();
            self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
                ed.merge_lsp_completions(converted.clone(), pos, trigger_char);
            });
        }
    }

    /// Provide offline built-in hover fallback when no external LSP is attached.
    pub(super) fn trigger_builtin_hover_fallback(
        &mut self,
        uri: &str,
        lang_id: &str,
        pos: Position,
    ) {
        if !rustcode_protocols::lsp::BuiltinLanguageService::supports_language(lang_id) {
            return;
        }
        let has_external_lsp = self
            .language_bridge
            .as_ref()
            .and_then(|b| b.lsp_manager.get_client(lang_id))
            .is_some_and(|c| c.is_running());
        if has_external_lsp {
            return;
        }
        let Some(text) = self
            .view
            .editor_area
            .any_editor_for_uri(uri)
            .filter(|ed| !ed.is_large_file())
            .map(EditorView::text)
        else {
            return;
        };
        let hover = self.builtin_languages.hover_for_text(
            uri,
            lang_id,
            &text,
            LspPosition::new(pos.line as u32, pos.column as u32),
        );
        if hover.is_some() {
            self.apply_lsp_hover_to_editor(uri, pos, hover);
        }
    }

    /// Trigger LSP `textDocument/foldingRange` asynchronously for `uri`.
    pub(super) fn trigger_lsp_folding_ranges(&self, uri: &str, lang_id: &str) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        if bridge.lsp_manager.get_client(lang_id).is_none() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let uri_owned = uri.to_string();
        let lang_owned = lang_id.to_string();
        let queue = Arc::clone(&self.pending_lsp_server_events);
        handle.spawn(async move {
            if let Ok(ranges) = bridge
                .lsp_manager
                .request_folding_ranges(&uri_owned, &lang_owned)
                .await
            {
                if !ranges.is_empty() {
                    queue
                        .lock()
                        .push(PendingLspServerEvent::FoldingRanges { uri: uri_owned, ranges });
                }
            }
        });
    }

    /// Trigger LSP `textDocument/rangeFormatting` for a selection range.
    pub(super) fn trigger_range_formatting(&self, range: Range) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let options = self.formatting_options_for_uri(&uri);
        let lsp_range = LspRange::new(
            LspPosition::new(range.start.line as u32, range.start.column as u32),
            LspPosition::new(range.end.line as u32, range.end.column as u32),
        );
        let queue = Arc::clone(&self.pending_lsp_results);
        handle.spawn(async move {
            if let Ok(edits) = bridge
                .lsp_manager
                .request_range_formatting(&uri, &lang_id, lsp_range, options)
                .await
            {
                if !edits.is_empty() {
                    queue.lock().push(PendingLspResult::Formatting {
                        uri,
                        edits,
                        save_after: false,
                    });
                }
            }
        });
    }

    /// Trigger LSP `textDocument/onTypeFormatting` when typing trigger characters (`}`, `;`, `\n`).
    pub(super) fn trigger_on_type_formatting(&self, pos: Position, ch: char) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        if bridge.lsp_manager.get_client(&lang_id).is_none() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let options = self.formatting_options_for_uri(&uri);
        let queue = Arc::clone(&self.pending_lsp_results);
        let ch_str = ch.to_string();
        handle.spawn(async move {
            if let Ok(edits) = bridge
                .lsp_manager
                .request_on_type_formatting(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                    &ch_str,
                    options,
                )
                .await
            {
                if !edits.is_empty() {
                    queue.lock().push(PendingLspResult::Formatting {
                        uri,
                        edits,
                        save_after: false,
                    });
                }
            }
        });
    }

    /// Trigger LSP `textDocument/diagnostic` (pull diagnostics) for `uri`.
    pub(super) fn trigger_pull_diagnostics(&self, uri: &str, lang_id: &str) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        if bridge.lsp_manager.get_client(lang_id).is_none() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let uri_owned = uri.to_string();
        let lang_owned = lang_id.to_string();
        handle.spawn(async move {
            if let Ok(Some(rustcode_protocols::lsp::DocumentDiagnosticReport::Full {
                items, ..
            })) = bridge
                .lsp_manager
                .request_document_diagnostic(&uri_owned, &lang_owned, None, None)
                .await
            {
                if let Some(client) = bridge.lsp_manager.get_client(&lang_owned) {
                    client.set_diagnostics(&uri_owned, items);
                }
            }
        });
    }

    /// Trigger LSP `workspace/symbol` query for QuickInput `#` mode.
    pub(super) fn trigger_lsp_workspace_symbols(&self, query: &str) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let q = query.to_string();
        let queue = Arc::clone(&self.pending_lsp_server_events);
        handle.spawn(async move {
            if let Ok(symbols) = bridge.lsp_manager.request_workspace_symbols(&q).await {
                if !symbols.is_empty() {
                    queue
                        .lock()
                        .push(PendingLspServerEvent::WorkspaceSymbols { symbols });
                }
            }
        });
    }

    /// Trigger LSP `textDocument/linkedEditingRange` (with offline HTML/JSX tag fallback!).
    pub(super) fn trigger_linked_editing_at(&mut self, pos: Position) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        if let Some(bridge) = self.language_bridge.clone() {
            if bridge.lsp_manager.get_client(&lang_id).is_some() {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let queue = Arc::clone(&self.pending_lsp_server_events);
                    handle.spawn(async move {
                        if let Ok(Some(res)) = bridge
                            .lsp_manager
                            .request_linked_editing_range(
                                &uri,
                                &lang_id,
                                LspPosition::new(pos.line as u32, pos.column as u32),
                            )
                            .await
                        {
                            queue.lock().push(PendingLspServerEvent::LinkedEditing {
                                uri,
                                ranges: res.ranges,
                            });
                        }
                    });
                    return;
                }
            }
        }
        // Offline HTML/JSX linked-tag editing fallback (guarded for tag languages & non-large files)
        if !matches!(
            lang_id.as_str(),
            "html" | "xml" | "javascriptreact" | "typescriptreact" | "jsx" | "tsx" | "vue" | "svelte"
        ) {
            return;
        }
        if let Some(text) = self
            .view
            .editor_area
            .any_editor_for_uri(&uri)
            .filter(|ed| !ed.is_large_file())
            .map(EditorView::text)
        {
            if let Some(res) = self.builtin_languages.linked_editing_range_for_text(
                &lang_id,
                &text,
                LspPosition::new(pos.line as u32, pos.column as u32),
            ) {
                let ed_ranges: Vec<Range> = res
                    .ranges
                    .into_iter()
                    .map(|r| {
                        Range::new(
                            Position::new(r.start.line as usize, r.start.character as usize),
                            Position::new(r.end.line as usize, r.end.character as usize),
                        )
                    })
                    .collect();
                self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                    ed.set_linked_editing_ranges(ed_ranges.clone());
                });
            }
        }
    }

    /// Broadcast `workspace/didChangeConfiguration` and file-operation notifications to active LSPs.
    pub(super) fn notify_lsp_configuration_changed(&self) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let settings = self.config.get_all();
        handle.spawn(async move {
            let _ = bridge
                .lsp_manager
                .notify_did_change_configuration(settings)
                .await;
        });
    }

    /// Notify active LSP servers about created/renamed/deleted workspace files + watched files.
    pub(super) fn notify_lsp_file_events(
        &self,
        created: &[PathBuf],
        renamed: &[(PathBuf, PathBuf)],
        deleted: &[PathBuf],
    ) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut watched = Vec::new();
        let create_ops: Vec<FileCreate> = created
            .iter()
            .map(|p| {
                let uri = rustcode_platform::path_to_file_uri(p);
                watched.push(FileEvent {
                    uri: uri.clone(),
                    typ: FileChangeType::Created,
                });
                FileCreate { uri }
            })
            .collect();
        let rename_ops: Vec<FileRename> = renamed
            .iter()
            .map(|(old_p, new_p)| {
                let old_uri = rustcode_platform::path_to_file_uri(old_p);
                let new_uri = rustcode_platform::path_to_file_uri(new_p);
                watched.push(FileEvent {
                    uri: old_uri.clone(),
                    typ: FileChangeType::Deleted,
                });
                watched.push(FileEvent {
                    uri: new_uri.clone(),
                    typ: FileChangeType::Created,
                });
                FileRename { old_uri, new_uri }
            })
            .collect();
        let delete_ops: Vec<FileDelete> = deleted
            .iter()
            .map(|p| {
                let uri = rustcode_platform::path_to_file_uri(p);
                watched.push(FileEvent {
                    uri: uri.clone(),
                    typ: FileChangeType::Deleted,
                });
                FileDelete { uri }
            })
            .collect();
        let langs: Vec<String> = self
            .tracked_documents
            .values()
            .map(|(l, _)| l.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        handle.spawn(async move {
            if !watched.is_empty() {
                let _ = bridge
                    .lsp_manager
                    .notify_did_change_watched_files(watched)
                    .await;
            }
            for lang in langs {
                if let Some(client) = bridge.lsp_manager.get_client(&lang) {
                    if !create_ops.is_empty() {
                        let _ = client.did_create_files(create_ops.clone()).await;
                    }
                    if !rename_ops.is_empty() {
                        let _ = client.did_rename_files(rename_ops.clone()).await;
                    }
                    if !delete_ops.is_empty() {
                        let _ = client.did_delete_files(delete_ops.clone()).await;
                    }
                }
            }
        });
    }

    // ── Hierarchy Lazy Expand, Peek Hierarchy & Problems Panel Actions ──────

    fn seed_peek_hierarchy_preview(&mut self, uri: &str) {
        let content = self
            .view
            .editor_area
            .any_editor_for_uri(uri)
            .filter(|ed| !ed.is_large_file())
            .map(EditorView::text)
            .or_else(|| {
                if self.view.editor_area.any_editor_for_uri(uri).is_some() {
                    None
                } else {
                    std::fs::read_to_string(rustcode_platform::file_uri_to_path(uri)).ok()
                }
            })
            .unwrap_or_default();
        self.view
            .peek_hierarchy
            .set_preview_document(uri.to_string(), &content);
    }

    pub fn trigger_peek_call_hierarchy_at(&self, pos: Position, mode: HierarchyMode) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_server_events);
        handle.spawn(async move {
            let items = bridge
                .request_call_hierarchy_prepare(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            if let Some(root) = items.into_iter().next() {
                if matches!(mode, HierarchyMode::CallOutgoing) {
                    let outgoing = bridge.request_call_hierarchy_outgoing(&lang_id, &root).await;
                    queue.lock().push(PendingLspServerEvent::PeekCallHierarchy {
                        anchor_line: pos.line,
                        mode,
                        root: Some(root),
                        incoming: Vec::new(),
                        outgoing,
                    });
                } else {
                    let incoming = bridge.request_call_hierarchy_incoming(&lang_id, &root).await;
                    queue.lock().push(PendingLspServerEvent::PeekCallHierarchy {
                        anchor_line: pos.line,
                        mode,
                        root: Some(root),
                        incoming,
                        outgoing: Vec::new(),
                    });
                }
            }
        });
    }

    pub fn trigger_peek_type_hierarchy_at(&self, pos: Position, mode: HierarchyMode) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_server_events);
        handle.spawn(async move {
            let items = bridge
                .request_type_hierarchy_prepare(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            if let Some(root) = items.into_iter().next() {
                let relatives = if matches!(mode, HierarchyMode::TypeSubtypes) {
                    bridge.request_type_hierarchy_subtypes(&lang_id, &root).await
                } else {
                    bridge
                        .request_type_hierarchy_supertypes(&lang_id, &root)
                        .await
                };
                queue.lock().push(PendingLspServerEvent::PeekTypeHierarchy {
                    anchor_line: pos.line,
                    mode,
                    root: Some(root),
                    relatives,
                });
            }
        });
    }

    /// Dispatch any pending lazy-expand requests from `HierarchyView` or `PeekHierarchyWidget` to LSP.
    pub(super) fn drain_hierarchy_lazy_requests(&mut self) {
        let sidebar_reqs = self.view.hierarchy_view.take_pending_load_requests();
        let peek_reqs = self.view.peek_hierarchy.tree.take_pending_load_requests();
        if sidebar_reqs.is_empty() && peek_reqs.is_empty() {
            return;
        }
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let lang = self
            .active_editor_uri_and_lang()
            .map(|(_, l)| l)
            .unwrap_or_else(|| "rust".to_string());
        for (req, for_peek) in sidebar_reqs
            .into_iter()
            .map(|r| (r, false))
            .chain(peek_reqs.into_iter().map(|r| (r, true)))
        {
            let b = Arc::clone(&bridge);
            let l = lang.clone();
            let queue = Arc::clone(&self.pending_lsp_server_events);
            handle.spawn(async move {
                match req {
                    HierarchyLazyLoadRequest::CallIncoming { path, item } => {
                        let incoming = b.request_call_hierarchy_incoming(&l, &item).await;
                        queue.lock().push(PendingLspServerEvent::HierarchyChildren {
                            path,
                            mode: HierarchyMode::CallIncoming,
                            incoming,
                            outgoing: Vec::new(),
                            types: Vec::new(),
                            for_peek,
                        });
                    }
                    HierarchyLazyLoadRequest::CallOutgoing { path, item } => {
                        let outgoing = b.request_call_hierarchy_outgoing(&l, &item).await;
                        queue.lock().push(PendingLspServerEvent::HierarchyChildren {
                            path,
                            mode: HierarchyMode::CallOutgoing,
                            incoming: Vec::new(),
                            outgoing,
                            types: Vec::new(),
                            for_peek,
                        });
                    }
                    HierarchyLazyLoadRequest::TypeSupertypes { path, item } => {
                        let types = b.request_type_hierarchy_supertypes(&l, &item).await;
                        queue.lock().push(PendingLspServerEvent::HierarchyChildren {
                            path,
                            mode: HierarchyMode::TypeSupertypes,
                            incoming: Vec::new(),
                            outgoing: Vec::new(),
                            types,
                            for_peek,
                        });
                    }
                    HierarchyLazyLoadRequest::TypeSubtypes { path, item } => {
                        let types = b.request_type_hierarchy_subtypes(&l, &item).await;
                        queue.lock().push(PendingLspServerEvent::HierarchyChildren {
                            path,
                            mode: HierarchyMode::TypeSubtypes,
                            incoming: Vec::new(),
                            outgoing: Vec::new(),
                            types,
                            for_peek,
                        });
                    }
                }
            });
        }
    }

    pub(super) fn handle_peek_hierarchy_action(&mut self, action: PeekHierarchyAction) {
        match action {
            PeekHierarchyAction::NavigateAndClose { uri, range } => {
                self.view.peek_hierarchy.close();
                let loc = LspLocation {
                    uri,
                    range: LspRange::new(
                        LspPosition::new(range.start.line as u32, range.start.column as u32),
                        LspPosition::new(range.end.line as u32, range.end.column as u32),
                    ),
                };
                self.navigate_to_definition_locations(&[loc]);
            }
            PeekHierarchyAction::PreviewSelection { uri, .. } => {
                self.seed_peek_hierarchy_preview(&uri);
            }
            PeekHierarchyAction::SwitchMode(next_mode) => {
                let pos = self.peek_hierarchy_switch_position();
                match next_mode {
                    HierarchyMode::CallIncoming | HierarchyMode::CallOutgoing => {
                        self.trigger_peek_call_hierarchy_at(pos, next_mode);
                    }
                    HierarchyMode::TypeSupertypes | HierarchyMode::TypeSubtypes => {
                        self.trigger_peek_type_hierarchy_at(pos, next_mode);
                    }
                }
            }
            PeekHierarchyAction::LoadChildren(_) => {
                self.drain_hierarchy_lazy_requests();
            }
            PeekHierarchyAction::Close => {
                self.view.peek_hierarchy.close();
            }
        }
    }

    /// Compute the exact symbol position for `PeekHierarchyAction::SwitchMode`, preserving the
    /// root item's `selection_range.start` (line AND column) when available.
    pub(super) fn peek_hierarchy_switch_position(&self) -> Position {
        self.view
            .peek_hierarchy
            .tree
            .root
            .as_ref()
            .map(|r| r.selection_range.start)
            .unwrap_or_else(|| Position::new(self.view.peek_hierarchy.anchor_line, 0))
    }

    /// Handle extended Problems panel actions (`TriggerQuickFix`, `CopyMessage`, `CopyJson`, etc.).
    pub(super) fn handle_problems_action(&mut self, action: ProblemsAction) {
        match action {
            ProblemsAction::JumpToLocation { uri, position } => {
                let loc = LspLocation {
                    uri,
                    range: LspRange::new(
                        LspPosition::new(position.line as u32, position.column as u32),
                        LspPosition::new(position.line as u32, position.column as u32),
                    ),
                };
                self.navigate_to_definition_locations(&[loc]);
            }
            ProblemsAction::TriggerQuickFix { uri, diagnostic } => {
                let loc = LspLocation {
                    uri,
                    range: LspRange::new(
                        LspPosition::new(
                            diagnostic.range.start.line as u32,
                            diagnostic.range.start.column as u32,
                        ),
                        LspPosition::new(
                            diagnostic.range.end.line as u32,
                            diagnostic.range.end.column as u32,
                        ),
                    ),
                };
                self.navigate_to_definition_locations(&[loc]);
                self.trigger_quick_fixes();
            }
            ProblemsAction::CopyMessage(msg) | ProblemsAction::CopyJson(msg) => {
                let _ = self.clipboard_backend.write_text(&msg);
            }
            ProblemsAction::ToggleFile { .. }
            | ProblemsAction::FilterChanged(_)
            | ProblemsAction::ViewModeChanged(_)
            | ProblemsAction::SeverityFilterChanged
            | ProblemsAction::ActiveFileOnlyChanged(_) => {}
        }
    }

    // ── M6.2 Full DAP, Reverse Requests, `js-debug`, Inline Values & Views ─

    /// Drain DAP reverse requests (`runInTerminal`, `startDebugging`), adapter `stderr`,
    /// extended Debug UI actions, and async Disassembly/Memory/Hover/Watch results.
    pub(super) fn poll_dap_extended(&mut self) -> bool {
        let mut changed = false;

        // 1. Drain bridge events (stderr -> Debug Console, typed events, reverse requests)
        let host_reqs = self
            .view
            .debug_sidebar
            .drain_bridge_events(Some(&mut self.view.debug_console));
        for req in host_reqs {
            changed = true;
            match req {
                DapBridgeEvent::RunInTerminal(args) => {
                    let cwd = (!args.cwd.is_empty())
                        .then(|| PathBuf::from(&args.cwd))
                        .or_else(|| self.view.workspace.folders().first().map(|f| f.path.clone()));
                    let title = args
                        .title
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Debug Terminal");
                    self.view.layout.mutate(|l| {
                        l.panel_visible = true;
                        l.set_panel_tab("terminal");
                    });
                    self.sync_terminal_pty_mode();
                    let term_id = self
                        .view
                        .terminal_panel
                        .create_terminal(Some(title), None, cwd);
                    if !args.args.is_empty() {
                        let cmd_line = args.args.join(" ");
                        if let Some(term) = self.view.terminal_panel.manager.terminal_mut(&term_id)
                        {
                            if term.has_pty() {
                                let _ = term.send_pty_str(&format!("{cmd_line}\n"));
                            } else {
                                term.execute_command(&cmd_line);
                            }
                        }
                    }
                    self.view.debug_console.append_output(
                        "console",
                        &format!("[runInTerminal] Started '{title}'\n"),
                    );
                }
                DapBridgeEvent::StartDebugging(args) => {
                    let child_name = args
                        .configuration
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Child Debug Session")
                        .to_string();
                    let child_type = args
                        .configuration
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("node")
                        .to_string();
                    let next_child_idx = self.view.debug_sidebar.session.sessions.len() + 1;
                    self.view.debug_sidebar.session.sessions.push(
                        crate::debug::DebugSubSession {
                            id: format!("child-{next_child_idx}"),
                            name: child_name.clone(),
                            session_type: child_type,
                            is_paused: false,
                            active_thread_id: None,
                            active_frame_id: None,
                            threads: Vec::new(),
                            thread_paused: HashMap::new(),
                            thread_frames: HashMap::new(),
                            expanded: true,
                        },
                    );
                    self.view.debug_console.append_output(
                        "console",
                        &format!("[startDebugging] Launched child session '{child_name}'\n"),
                    );
                }
                DapBridgeEvent::AdapterStderr(_) | DapBridgeEvent::TypedEvent(_) => {}
            }
        }

        // 2. Drain extended Debug UI actions from DebugSidebarView
        let ext_actions = self.view.debug_sidebar.take_extended_actions();
        for act in ext_actions {
            changed = true;
            self.handle_debug_extended_action(act);
        }

        // 3. Drain async DAP results (Hover eval, Watch, Completions, Disassembly, Memory, Child Vars)
        let async_results: Vec<PendingDapAsyncResult> = {
            let mut guard = self.pending_dap_async_results.lock();
            std::mem::take(&mut *guard)
        };
        for res in async_results {
            changed = true;
            match res {
                PendingDapAsyncResult::HoverEval {
                    expression,
                    anchor,
                    body,
                } => {
                    self.view.debug_hover.show(expression, body, anchor);
                }
                PendingDapAsyncResult::WatchEval { id, result } => match result {
                    Ok(body) => {
                        self.view
                            .debug_sidebar
                            .watch
                            .apply_evaluation(id, body);
                    }
                    Err(err) => {
                        self.view.debug_sidebar.watch.apply_error(id, err);
                    }
                },
                PendingDapAsyncResult::ConsoleCompletions { items } => {
                    self.view.debug_console.set_completions(items);
                }
                PendingDapAsyncResult::Disassembly {
                    memory_reference,
                    instructions,
                } => {
                    let uri = format!("debug-disassembly://{memory_reference}");
                    let title = format!("Disassembly ({memory_reference})");
                    let view = self
                        .view
                        .disassembly_views
                        .entry(uri.clone())
                        .or_default();
                    view.set_instructions(&memory_reference, instructions, None);
                    self.view
                        .editor_area
                        .model
                        .current_group()
                        .open_tab(&uri, &title, false);
                }
                PendingDapAsyncResult::MemoryRead {
                    memory_reference,
                    response,
                } => {
                    let uri = format!("debug-memory://{memory_reference}");
                    let title = format!("Memory ({memory_reference})");
                    let view = self
                        .view
                        .memory_views
                        .entry(uri.clone())
                        .or_default();
                    let _ = view.load_from_response(&memory_reference, &response);
                    self.view
                        .editor_area
                        .model
                        .current_group()
                        .open_tab(&uri, &title, false);
                }
                PendingDapAsyncResult::ChildVariables {
                    variables_reference,
                    variables,
                } => {
                    self.view
                        .debug_sidebar
                        .apply_variables(variables_reference, variables.clone());
                    if self.view.debug_hover.is_visible {
                        self.view
                            .debug_hover
                            .apply_children(variables_reference, variables);
                    }
                }
            }
        }

        // 4. Refresh inline debug values when paused
        if self.view.debug_sidebar.session.is_active && self.view.debug_sidebar.session.is_paused {
            self.sync_inline_debug_values();
        } else {
            self.clear_inline_debug_values();
        }

        changed
    }

    /// Handle extended M6.2 Debug UI actions (`setVariable`, lazy variable expand, Watch eval,
    /// function/exception/data breakpoints, `restartFrame`, compounds, Disassembly, Memory, completions).
    pub(super) fn handle_debug_extended_action(&mut self, action: DebugExtendedAction) {
        let client_opt = self.dap_client.clone();
        let frame_id = self.view.debug_sidebar.session.active_frame_id;
        let async_q = Arc::clone(&self.pending_dap_async_results);

        match action {
            DebugExtendedAction::CopyVariableValue(s)
            | DebugExtendedAction::CopyVariableExpression(s) => {
                let _ = self.clipboard_backend.write_text(&s);
            }
            DebugExtendedAction::ExpandVariables { variables_reference } => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    handle.spawn(async move {
                        if let Ok(variables) = client.variables(variables_reference).await {
                            async_q.lock().push(PendingDapAsyncResult::ChildVariables {
                                variables_reference,
                                variables,
                            });
                        }
                    });
                }
            }
            DebugExtendedAction::SetVariable {
                variables_reference,
                name,
                value,
            } => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    handle.spawn(async move {
                        if client
                            .set_variable(variables_reference, &name, &value)
                            .await
                            .is_ok()
                        {
                            if let Ok(variables) = client.variables(variables_reference).await {
                                async_q.lock().push(PendingDapAsyncResult::ChildVariables {
                                    variables_reference,
                                    variables,
                                });
                            }
                        }
                    });
                }
            }
            DebugExtendedAction::EvaluateWatch { id, expression } => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    handle.spawn(async move {
                        let res = client
                            .evaluate_with_context(&expression, frame_id, Some("watch"))
                            .await
                            .map_err(|e| e.to_string());
                        async_q
                            .lock()
                            .push(PendingDapAsyncResult::WatchEval { id, result: res });
                    });
                }
            }
            DebugExtendedAction::EvaluateAllWatches => {
                let entries: Vec<(u64, String)> = self
                    .view
                    .debug_sidebar
                    .watch
                    .expressions
                    .iter()
                    .map(|w| (w.id, w.expression.clone()))
                    .collect();
                for (id, expression) in entries {
                    self.handle_debug_extended_action(DebugExtendedAction::EvaluateWatch {
                        id,
                        expression,
                    });
                }
            }
            DebugExtendedAction::SyncSourceBreakpoints { path } => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    let targets: Vec<(String, Vec<rustcode_protocols::dap::SourceBreakpoint>)> =
                        if let Some(p) = path {
                            let bps = self
                                .view
                                .debug_sidebar
                                .breakpoints_state
                                .active_source_breakpoints_for(&p);
                            vec![(p, bps)]
                        } else {
                            let distinct_paths: std::collections::BTreeSet<String> = self
                                .view
                                .debug_sidebar
                                .breakpoints_state
                                .source_breakpoints
                                .iter()
                                .map(|b| b.path.clone())
                                .collect();
                            distinct_paths
                                .into_iter()
                                .map(|p| {
                                    let bps = self
                                        .view
                                        .debug_sidebar
                                        .breakpoints_state
                                        .active_source_breakpoints_for(&p);
                                    (p, bps)
                                })
                                .collect()
                        };
                    handle.spawn(async move {
                        for (p, bps) in targets {
                            let resolved = if rustcode_platform::is_file_uri(&p) {
                                rustcode_platform::file_uri_to_path(&p)
                                    .to_string_lossy()
                                    .into_owned()
                            } else {
                                p
                            };
                            let _ = client.set_breakpoints(&resolved, &bps).await;
                        }
                    });
                }
            }
            DebugExtendedAction::SyncFunctionBreakpoints => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    let fbps = self
                        .view
                        .debug_sidebar
                        .breakpoints_state
                        .active_function_breakpoints();
                    handle.spawn(async move {
                        let _ = client.set_function_breakpoints(&fbps).await;
                    });
                }
            }
            DebugExtendedAction::SyncExceptionBreakpoints => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    let (filters, filter_opts) = self
                        .view
                        .debug_sidebar
                        .breakpoints_state
                        .active_exception_filter_args();
                    handle.spawn(async move {
                        let _ = client
                            .set_exception_breakpoints(&filters, filter_opts, None)
                            .await;
                    });
                }
            }
            DebugExtendedAction::SyncDataBreakpoints => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    let dbps = self
                        .view
                        .debug_sidebar
                        .breakpoints_state
                        .active_data_breakpoints();
                    handle.spawn(async move {
                        let _ = client.set_data_breakpoints(&dbps).await;
                    });
                }
            }
            DebugExtendedAction::PauseThread { thread_id, .. } => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    handle.spawn(async move {
                        let _ = client.pause(thread_id).await;
                    });
                }
            }
            DebugExtendedAction::ContinueThread { thread_id, .. } => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    handle.spawn(async move {
                        let _ = client.continue_execution(thread_id).await;
                    });
                }
            }
            DebugExtendedAction::RestartFrame { frame_id } => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    handle.spawn(async move {
                        let _ = client.restart_frame(frame_id).await;
                    });
                }
            }
            DebugExtendedAction::SelectSubSession(id) => {
                self.view.debug_sidebar.session.active_session_id = Some(id);
            }
            DebugExtendedAction::StartCompound { name } => {
                self.start_debug_compound_sync(&name);
            }
            DebugExtendedAction::AddLaunchConfiguration => {
                // Same as Debug: Add Configuration: ask for the debugger, write its entry.
                self.configure_launch_json(true);
            }
            DebugExtendedAction::RequestCompletions { text, column } => {
                if let (Some(client), Ok(handle)) =
                    (client_opt, tokio::runtime::Handle::try_current())
                {
                    handle.spawn(async move {
                        if let Ok(items) = client.completions(&text, column, frame_id, None).await {
                            async_q
                                .lock()
                                .push(PendingDapAsyncResult::ConsoleCompletions { items });
                        }
                    });
                }
            }
            DebugExtendedAction::OpenDisassembly { memory_reference } => {
                self.open_disassembly_view(&memory_reference);
            }
            DebugExtendedAction::OpenMemoryView { memory_reference } => {
                self.open_memory_view(&memory_reference);
            }
        }
    }

    /// Open a Disassembly tab backed by DAP `disassemble`.
    pub fn open_disassembly_view(&mut self, memory_reference: &str) {
        let uri = format!("debug-disassembly://{memory_reference}");
        let title = format!("Disassembly ({memory_reference})");
        self.view
            .disassembly_views
            .entry(uri.clone())
            .or_default();
        self.view
            .editor_area
            .model
            .current_group()
            .open_tab(&uri, &title, false);
        self.view.focused_region = FocusedRegion::Editor;

        if let (Some(client), Ok(handle)) = (
            self.dap_client.clone(),
            tokio::runtime::Handle::try_current(),
        ) {
            let mem_ref = memory_reference.to_string();
            let async_q = Arc::clone(&self.pending_dap_async_results);
            handle.spawn(async move {
                let args = DisassembleArguments {
                    memory_reference: mem_ref.clone(),
                    offset: None,
                    instruction_offset: Some(-8),
                    instruction_count: 64,
                    resolve_symbols: Some(true),
                };
                if let Ok(instructions) = client.disassemble(args).await {
                    async_q.lock().push(PendingDapAsyncResult::Disassembly {
                        memory_reference: mem_ref,
                        instructions,
                    });
                }
            });
        }
    }

    /// Open a Hex Memory Viewer tab backed by DAP `readMemory` / `writeMemory`.
    pub fn open_memory_view(&mut self, memory_reference: &str) {
        let uri = format!("debug-memory://{memory_reference}");
        let title = format!("Memory ({memory_reference})");
        self.view
            .memory_views
            .entry(uri.clone())
            .or_default();
        self.view
            .editor_area
            .model
            .current_group()
            .open_tab(&uri, &title, false);
        self.view.focused_region = FocusedRegion::Editor;

        if let (Some(client), Ok(handle)) = (
            self.dap_client.clone(),
            tokio::runtime::Handle::try_current(),
        ) {
            let mem_ref = memory_reference.to_string();
            let async_q = Arc::clone(&self.pending_dap_async_results);
            handle.spawn(async move {
                if let Ok(response) = client.read_memory(&mem_ref, Some(0), 256).await {
                    async_q.lock().push(PendingDapAsyncResult::MemoryRead {
                        memory_reference: mem_ref,
                        response,
                    });
                }
            });
        }
    }

    /// Evaluate a hovered identifier while paused in debugging and display `DebugHoverModel`.
    pub(super) fn trigger_debug_hover_eval(
        &self,
        expression: &str,
        anchor: rustcode_platform::render::Point,
    ) {
        if !self.view.debug_sidebar.session.is_active || !self.view.debug_sidebar.session.is_paused
        {
            return;
        }
        let Some(client) = self.dap_client.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let expr = expression.to_string();
        let frame_id = self.view.debug_sidebar.session.active_frame_id;
        let async_q = Arc::clone(&self.pending_dap_async_results);
        handle.spawn(async move {
            if let Ok(body) = client
                .evaluate_with_context(&expr, frame_id, Some("hover"))
                .await
            {
                async_q.lock().push(PendingDapAsyncResult::HoverEval {
                    expression: expr,
                    anchor,
                    body,
                });
            }
        });
    }

    /// Compute a deterministic fingerprint of the current paused debug scopes & variables so
    /// `sync_inline_debug_values()` skips redundant text copies and decoration churn on poll ticks.
    fn debug_variables_fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        let sess = &self.view.debug_sidebar.session;
        sess.scopes.len().hash(&mut h);
        for scope in &sess.scopes {
            scope.name.hash(&mut h);
            scope.variables_reference.hash(&mut h);
            if let Some(vars) = sess.variables.get(&scope.variables_reference) {
                vars.len().hash(&mut h);
                for var in vars {
                    var.name.hash(&mut h);
                    var.value.hash(&mut h);
                }
            }
        }
        h.finish()
    }

    /// Clear all `"debug.inlineValues"` decorations previously applied to open editors without
    /// touching unrelated LSP `inlay_hints`.
    fn clear_inline_debug_value_decorations(&mut self) {
        if self.inline_debug_value_uris.is_empty() && self.inline_debug_values_cache.is_none() {
            return;
        }
        let uris: Vec<String> = self.inline_debug_value_uris.drain().collect();
        for uri in uris {
            self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed_mut| {
                ed_mut.remove_decoration_type(DEBUG_INLINE_VALUES_DECORATION_KEY);
            });
        }
        self.inline_debug_values_cache = None;
    }

    /// Compute and push inline debug variable annotations into the paused source editor
    /// (resolved from the active `StackFrame.source.path`, falling back to the active editor).
    ///
    /// Uses dedicated `"debug.inlineValues"` EOL `after` decorations (never clobbering LSP
    /// `inlay_hints`), caches `(uri, frame_id, stop_line, vars_fingerprint, doc_version_key)`,
    /// and skips `is_large_file()` editors.
    fn sync_inline_debug_values(&mut self) {
        let active_frame = self
            .view
            .debug_sidebar
            .session
            .active_frame_id
            .and_then(|fid| {
                self.view
                    .debug_sidebar
                    .session
                    .call_stack
                    .iter()
                    .find(|f| f.id == fid)
            })
            .or_else(|| self.view.debug_sidebar.session.call_stack.first())
            .cloned();
        let active_frame_id = active_frame
            .as_ref()
            .map(|f| f.id)
            .or(self.view.debug_sidebar.session.active_frame_id);
        let stop_line_1based = active_frame.as_ref().map(|f| f.line).unwrap_or(1);

        let target_uri = active_frame
            .as_ref()
            .and_then(|f| f.source.as_ref())
            .and_then(|s| s.path.as_deref())
            .and_then(|p| {
                if self.view.editor_area.any_editor_for_uri(p).is_some() {
                    Some(p.to_string())
                } else {
                    let uri = rustcode_platform::path_to_file_uri(Path::new(p));
                    self.view
                        .editor_area
                        .any_editor_for_uri(&uri)
                        .is_some()
                        .then_some(uri)
                }
            })
            .or_else(|| {
                self.view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .map(|t| t.uri.clone())
                    .filter(|u| self.view.editor_area.any_editor_for_uri(u).is_some())
            });

        let Some(uri) = target_uri else {
            self.clear_inline_debug_value_decorations();
            return;
        };
        let Some((is_large, doc_version_key)) = self
            .view
            .editor_area
            .any_editor_for_uri(&uri)
            .map(|ed| {
                let ver = ed
                    .document
                    .as_ref()
                    .map(|d| d.read().version_id)
                    .unwrap_or(0);
                let len = ed.buffer.read().len() as u64;
                (ed.is_large_file(), ver.wrapping_mul(31).wrapping_add(len))
            })
        else {
            self.clear_inline_debug_value_decorations();
            return;
        };

        let vars_fp = self.debug_variables_fingerprint();
        let cache_key = (
            uri.clone(),
            active_frame_id,
            stop_line_1based,
            vars_fp,
            doc_version_key,
        );
        if self.inline_debug_values_cache.as_ref() == Some(&cache_key) {
            return;
        }

        // Clear any stale inline debug decorations on other URIs before updating `uri`.
        let stale_uris: Vec<String> = self
            .inline_debug_value_uris
            .iter()
            .filter(|u| u.as_str() != uri.as_str())
            .cloned()
            .collect();
        for stale in stale_uris {
            self.inline_debug_value_uris.remove(&stale);
            self.view.editor_area.for_each_editor_for_uri_mut(&stale, |ed_mut| {
                ed_mut.remove_decoration_type(DEBUG_INLINE_VALUES_DECORATION_KEY);
            });
        }

        if is_large {
            if self.inline_debug_value_uris.remove(&uri) {
                self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed_mut| {
                    ed_mut.remove_decoration_type(DEBUG_INLINE_VALUES_DECORATION_KEY);
                });
            }
            self.inline_debug_values_cache = Some(cache_key);
            return;
        }

        let Some(text) = self
            .view
            .editor_area
            .any_editor_for_uri(&uri)
            .map(EditorView::text)
        else {
            return;
        };
        let source_lines: Vec<&str> = text.lines().collect();
        let inline_vals = compute_inline_debug_values(
            &source_lines,
            stop_line_1based,
            &self.view.debug_sidebar.session.scopes,
            &self.view.debug_sidebar.session.variables,
        );
        let items: Vec<EditorDecorationItem> = inline_vals
            .into_iter()
            .map(|v| EditorDecorationItem {
                range: Range::new(Position::new(v.line, 0), Position::new(v.line, 0)),
                hover_message: Some(format!("Inline Debug Value: {}", v.display_text)),
                render_options_override: Some(DecorationTypeOptions {
                    is_whole_line: true,
                    after: Some(DecorationAttachmentStyle {
                        content_text: Some(v.display_text),
                        color: Some(Rgba::new(0.82, 0.86, 0.94, 0.88)),
                        background_color: Some(Rgba::new(0.18, 0.24, 0.34, 0.55)),
                        margin: Some("0 0 0 12px".to_string()),
                        font_style: Some("italic".to_string()),
                        font_weight: None,
                    }),
                    ..Default::default()
                }),
            })
            .collect();

        if items.is_empty() {
            if self.inline_debug_value_uris.remove(&uri) {
                self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed_mut| {
                    ed_mut.remove_decoration_type(DEBUG_INLINE_VALUES_DECORATION_KEY);
                });
            }
        } else {
            self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed_mut| {
                ed_mut.set_decoration_type(
                    DEBUG_INLINE_VALUES_DECORATION_KEY,
                    DecorationTypeOptions {
                        is_whole_line: true,
                        ..Default::default()
                    },
                );
                ed_mut.set_decorations(DEBUG_INLINE_VALUES_DECORATION_KEY, items.clone());
            });
            self.inline_debug_value_uris.insert(uri);
        }
        self.inline_debug_values_cache = Some(cache_key);
    }

    fn clear_inline_debug_values(&mut self) {
        self.clear_inline_debug_value_decorations();
        if self.active_post_debug_task.is_some() && !self.view.debug_sidebar.session.is_active {
            if let Some(task_label) = self.active_post_debug_task.take() {
                self.run_task_by_label(&task_label);
            }
        }
    }

    /// Start a compound launch configuration by name (launching all member configurations).
    pub fn start_debug_compound_sync(&mut self, compound_name: &str) -> bool {
        let Some(compound) = self
            .view
            .debug_sidebar
            .launch_compounds
            .iter()
            .find(|c| c.name == compound_name)
            .cloned()
        else {
            return false;
        };
        if let Some(task) = compound.pre_launch_task.as_deref() {
            self.run_task_by_label(task);
        }
        let mut started_any = false;
        for cfg_ref in &compound.configurations {
            let name = cfg_ref.name();
            if let Some(idx) = self
                .view
                .debug_sidebar
                .launch_configurations
                .iter()
                .position(|c| c.name == name)
            {
                self.view.debug_sidebar.select_launch_configuration(idx);
                let session_type = self.view.debug_sidebar.launch_configurations[idx]
                    .adapter_type
                    .clone();
                self.view.debug_sidebar.session.sessions.push(
                    crate::debug::DebugSubSession {
                        id: format!("compound:{compound_name}:{name}"),
                        name: name.to_string(),
                        session_type,
                        is_paused: false,
                        active_thread_id: None,
                        active_frame_id: None,
                        threads: Vec::new(),
                        thread_paused: HashMap::new(),
                        thread_frames: HashMap::new(),
                        expanded: true,
                    },
                );
                started_any = true;
            }
        }
        if started_any {
            self.pending_debug_start = true;
            self.view.debug_console.append_output(
                "console",
                &format!("Starting compound launch '{}'\n", compound_name),
            );
        }
        started_any
    }

    /// Full M6.2 debug launch pipeline: trust check, multi-root `${workspaceFolder:...}` +
    /// `${input:...}` QuickInput collection, `preLaunchTask`/`postDebugTask`, `js-debug` +
    /// Node Inspector CDP<->DAP bridge (`launch_dap_for_config`), `initialize`, `launch`/`attach`,
    /// full breakpoint sync (`source`/`function`/`exception`/`data`), and `configurationDone`.
    pub async fn start_debug_session_full(
        &mut self,
        config_index: Option<usize>,
    ) -> Result<(), String> {
        if !self.is_workspace_trusted() {
            self.pending_trust_action = Some(PendingTrustAction::RunDebugSession(config_index));
            self.push_restricted_action_prompt("Debugging (launch.json)");
            return Err(
                "Workspace is untrusted (Restricted Mode). Trust the workspace to start debugging."
                    .to_string(),
            );
        }
        if let Some(idx) = config_index {
            self.view.debug_sidebar.select_launch_configuration(idx);
        }
        let ws_root = self
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.clone())
            .unwrap_or_else(|| PathBuf::from("."));

        // Resume if a `${input:...}` QuickInput flow just finished collecting all answers.
        let (base_cfg, pre_resolved_inputs, pre_post_debug_task) = if self
            .pending_dap_input_launch
            .as_ref()
            .is_some_and(|p| p.remaining_inputs.is_empty())
        {
            let completed = self.pending_dap_input_launch.take().unwrap();
            (
                completed.config,
                completed.resolved_inputs,
                completed.post_debug_task,
            )
        } else if let Some(cfg) = self.pending_dynamic_debug_config.take() {
            // Chosen in `Select debugger` (F5 with nothing in launch.json): run it once.
            (cfg, HashMap::new(), None)
        } else if let Some(cfg) = self
            .view
            .debug_sidebar
            .active_launch_configuration()
            .cloned()
        {
            // Collect declared `inputs` from multi-root / root launch.json files.
            let mut declared_inputs: Vec<LaunchInput> = self
                .view
                .debug_sidebar
                .multi_root_configs
                .iter()
                .flat_map(|fc| fc.config_file.inputs.iter().cloned())
                .collect();
            if declared_inputs.is_empty() {
                if let Ok(parsed) = rustcode_protocols::dap::load_launch_json(&ws_root) {
                    declared_inputs = parsed.inputs;
                }
            }
            if !declared_inputs.is_empty() {
                let raw_json = serde_json::to_string(&cfg).unwrap_or_default();
                let needed: Vec<LaunchInput> = declared_inputs
                    .into_iter()
                    .filter(|inp| raw_json.contains(&format!("${{input:{}}}", inp.id())))
                    .collect();
                if !needed.is_empty() {
                    self.pending_dap_input_launch = Some(PendingDapInputLaunch {
                        post_debug_task: cfg.post_debug_task().map(ToString::to_string),
                        config: cfg,
                        remaining_inputs: needed,
                        resolved_inputs: HashMap::new(),
                    });
                    let _ = self.prompt_next_dap_input();
                    return Ok(());
                }
            }
            (cfg, HashMap::new(), None)
        } else if self.dap_client.is_some() {
            (
                LaunchConfiguration {
                    name: "Attached Adapter".to_string(),
                    adapter_type: "rustcode".to_string(),
                    request: "launch".to_string(),
                    program: None,
                    args: Vec::new(),
                    cwd: Some(ws_root.to_string_lossy().into_owned()),
                    env: HashMap::new(),
                    stop_on_entry: None,
                    pre_launch_task: None,
                    extra: serde_json::Map::new(),
                },
                HashMap::new(),
                None,
            )
        } else {
            return Err("No launch configuration available in .vscode/launch.json".to_string());
        };

        let mut var_ctx = LaunchVariableContext::new(&ws_root);
        for folder in self.view.workspace.folders() {
            var_ctx = var_ctx.with_workspace_folder(&folder.name, &folder.path);
        }
        if let Some(ed) = self.view.editor_area.active_editor() {
            let pos = ed.primary_position();
            var_ctx = var_ctx.with_line_number((pos.line + 1) as u32);
            if let Some(doc) = &ed.document {
                if let Some(af) = doc.read().path.clone() {
                    if let Some(owner) = self
                        .view
                        .workspace
                        .folders()
                        .iter()
                        .find(|f| rustcode_platform::path_starts_with(&af, &f.path))
                    {
                        var_ctx = var_ctx.with_file_workspace_folder(&owner.path);
                    }
                    var_ctx = var_ctx.with_active_file(af);
                }
            }
        }
        for (id, val) in pre_resolved_inputs {
            var_ctx = var_ctx.with_input(id, val);
        }
        let resolved_cfg = base_cfg.resolve(&var_ctx);

        if let Some(pre_task) = resolved_cfg.pre_launch_task.as_deref() {
            if !pre_task.trim().is_empty() {
                self.run_task_by_label(pre_task);
            }
        }
        self.active_post_debug_task = resolved_cfg
            .post_debug_task()
            .map(ToString::to_string)
            .or(pre_post_debug_task);

        let client = if let Some(existing) = self
            .dap_client
            .as_ref()
            .filter(|c| c.is_running())
            .cloned()
        {
            existing
        } else {
            self.spawn_dap_client_for_config(&resolved_cfg, &ws_root)
                .await?
        };

        let caps = client
            .initialize(InitializeRequestArguments {
                client_id: Some("rustcode".to_string()),
                client_name: Some("RustCode".to_string()),
                adapter_id: resolved_cfg.adapter_type.clone(),
                lines_start_at1: Some(true),
                columns_start_at1: Some(true),
                path_format: Some("path".to_string()),
                supports_variable_type: Some(true),
            })
            .await
            .map_err(|e| format!("DAP initialize failed: {e}"))?;
        self.view
            .debug_sidebar
            .breakpoints_state
            .update_exception_filters_from_capabilities(&caps);

        let launch_val = serde_json::to_value(&resolved_cfg)
            .map_err(|e| format!("DAP config error: {e}"))?;
        match resolved_cfg.request_kind() {
            Some(LaunchRequestKind::Attach) => client
                .attach(launch_val)
                .await
                .map_err(|e| format!("DAP attach failed: {e}"))?,
            _ => client
                .launch(launch_val)
                .await
                .map_err(|e| format!("DAP launch failed: {e}"))?,
        }

        // Sync legacy map into BreakpointsSectionState and push all breakpoint types.
        self.view
            .debug_sidebar
            .breakpoints_state
            .sync_from_legacy_map(&self.view.debug_sidebar.session.breakpoints);
        let _ = self
            .view
            .debug_sidebar
            .breakpoints_state
            .sync_all_to_client(&client)
            .await;

        client
            .configuration_done()
            .await
            .map_err(|e| format!("DAP configurationDone failed: {e}"))?;

        self.view.debug_sidebar.on_session_started();
        self.view.debug_toolbar.on_session_started(false);
        self.view.debug_console.append_output(
            "console",
            &format!("Started debug session: {}\n", resolved_cfg.name),
        );
        self.drain_pending_dap_events();
        Ok(())
    }

    /// Spawn a debug adapter using `launch_dap_for_config` (`js-debug` resolver + Node Inspector
    /// CDP<->DAP bridge + generic stdio adapter fallback).
    pub async fn spawn_dap_client_for_config(
        &mut self,
        resolved_cfg: &LaunchConfiguration,
        ws_root: &Path,
    ) -> Result<Arc<DapClient>, String> {
        let cwd = resolved_cfg
            .cwd
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| Some(ws_root.to_path_buf()));
        let opts = JsDebugSearchOptions {
            workspace_root: Some(ws_root.to_path_buf()),
            ..Default::default()
        };
        if rustcode_protocols::dap::js_debug::JsDebugAdapterKind::is_js_debug_type(
            &resolved_cfg.adapter_type,
        ) || resolved_cfg.extra.contains_key("adapterCommand")
        {
            let client = launch_dap_for_config(resolved_cfg, cwd, &opts)
                .await
                .map_err(|e| {
                    let msg = format!("Failed to start debug adapter / js-debug bridge: {e}");
                    self.view
                        .debug_console
                        .append_output("stderr", &format!("{msg}\n"));
                    msg
                })?;
            let arc_client = Arc::new(client);
            self.attach_dap_client(Arc::clone(&arc_client));
            return Ok(arc_client);
        }

        // A debugger extension (such as Python Debugger with its bundled debugpy) says how to
        // start its adapter through a DebugAdapterDescriptorFactory; use that when it answers.
        if let Some((command, args, desc_cwd)) =
            self.ext_debug_adapter_executable(resolved_cfg).await
        {
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            if let Ok(spawned) =
                DapClient::spawn_process(&command, &arg_refs, desc_cwd.or(cwd.clone()))
            {
                let arc_client = Arc::new(spawned);
                self.attach_dap_client(Arc::clone(&arc_client));
                return Ok(arc_client);
            }
        }
        let adapter_cmd = match resolved_cfg.adapter_type.as_str() {
            "lldb" | "codelldb" => "codelldb".to_string(),
            "cppdbg" | "gdb" => "gdb".to_string(),
            "python" | "debugpy" => "python".to_string(),
            other => other.to_string(),
        };
        let adapter_args: Vec<String> = match resolved_cfg.adapter_type.as_str() {
            "cppdbg" | "gdb" => vec!["-i".to_string(), "dap".to_string()],
            "python" | "debugpy" => vec!["-m".to_string(), "debugpy.adapter".to_string()],
            _ => Vec::new(),
        };
        let arg_refs: Vec<&str> = adapter_args.iter().map(String::as_str).collect();
        let spawned = DapClient::spawn_process(&adapter_cmd, &arg_refs, cwd).map_err(|e| {
            let msg = format!("Failed to start debug adapter '{adapter_cmd}': {e}");
            self.view
                .debug_console
                .append_output("stderr", &format!("{msg}\n"));
            msg
        })?;
        let arc_client = Arc::new(spawned);
        self.attach_dap_client(Arc::clone(&arc_client));
        Ok(arc_client)
    }

    /// Prompt for any unresolved `${input:...}` variables in `config` via QuickInput before launching.
    pub(super) fn prompt_next_dap_input(&mut self) -> bool {
        let next = {
            let Some(pending) = self.pending_dap_input_launch.as_ref() else {
                return false;
            };
            let Some(first) = pending.remaining_inputs.first() else {
                return false;
            };
            first.clone()
        };
        match next {
            LaunchInput::PromptString {
                id,
                description,
                default,
                password,
            } => {
                self.pending_local_prompt = Some(PendingLocalPrompt::DapInputValue {
                    input_id: id.clone(),
                });
                self.view.prompt_overlay.open_local_input_box(
                    &format!("local:dap.input.{id}"),
                    Some(description.clone().unwrap_or_else(|| format!("Input: {id}"))),
                    description,
                    default.clone(),
                    default,
                );
                if password {
                    self.view.prompt_overlay.set_password_mode(true);
                }
                true
            }
            LaunchInput::PickString {
                id,
                description,
                options,
                ..
            } => {
                let items: Vec<Value> = options
                    .iter()
                    .map(|opt| json!({ "label": opt.label(), "value": opt.value() }))
                    .collect();
                self.pending_local_prompt = Some(PendingLocalPrompt::DapInputValue {
                    input_id: id.clone(),
                });
                self.view.prompt_overlay.open_local_quick_pick(
                    &format!("local:dap.input.{id}"),
                    Some(description.unwrap_or_else(|| format!("Select {id}"))),
                    Some("Choose an input value".to_string()),
                    items,
                );
                true
            }
            LaunchInput::Command { id, command, .. } => {
                self.execute_command_from_dispatch(&command);
                self.handle_builtin_command_effects(&command);
                if let Some(pending) = self.pending_dap_input_launch.as_mut() {
                    if !pending.remaining_inputs.is_empty() {
                        pending.remaining_inputs.remove(0);
                    }
                    pending.resolved_inputs.insert(id, String::new());
                }
                self.prompt_next_dap_input()
            }
        }
    }

    // ── M6.3 Full Git Ops, `GIT_ASKPASS`, Editor Gutter Diff & Peek, Merge Editor ─

    /// Sync Git gutter diff bars onto the active editor from `GitBackend::gutter_diff`.
    pub fn sync_active_editor_git_gutter(&mut self) {
        let Some(backend) = self.view.scm_view.git_backend.clone() else {
            return;
        };
        let Some(tab) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .cloned()
        else {
            return;
        };
        if !rustcode_platform::is_file_uri(&tab.uri) && tab.uri.contains("://") {
            return;
        }
        let abs = rustcode_platform::file_uri_to_path(&tab.uri);
        let Some(rel) = rustcode_platform::path_strip_prefix(&abs, backend.root()) else {
            return;
        };
        let Ok(changes) = backend.gutter_diff(&rel) else {
            return;
        };
        let mut map: BTreeMap<usize, EditorGitChangeKind> = BTreeMap::new();
        for ch in &changes {
            let kind = match ch.kind {
                GitGutterChangeKind::Added => EditorGitChangeKind::Added,
                GitGutterChangeKind::Modified => EditorGitChangeKind::Modified,
                GitGutterChangeKind::Deleted => EditorGitChangeKind::Deleted,
            };
            let start = ch.start_line.saturating_sub(1);
            let end = ch.end_line.saturating_sub(1).max(start);
            for line in start..=end {
                map.insert(line, kind);
            }
        }
        self.view
            .editor_area
            .for_each_editor_for_uri_mut(&tab.uri, |ed| {
                ed.set_git_diff_lines(map.clone());
            });
    }

    /// Refresh SCM/Git caches and gutter decorations after an index-only mutation (such as
    /// staging/unstaging ranges from an in-memory buffer) without reloading open editors from disk.
    fn after_git_index_mutation(&mut self) {
        let _ = self.view.refresh_scm();
        self.view.scm_view.refresh_graph_and_sync_status();
        self.view.sync_scm_status_bar();
        self.invalidate_git_caches();
        self.sync_active_editor_git_gutter();
        self.sync_live_context_keys();
        self.sync_git_blame_and_timeline();
        self.sync_live_status_bar_items();
    }

    /// Open `GutterDiffPeekView` at the active editor's cursor (or clicked gutter) line.
    pub fn open_gutter_diff_peek_at_line(&mut self, line_1based: usize) -> bool {
        let Some(backend) = self.view.scm_view.git_backend.clone() else {
            return false;
        };
        let Some(tab) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .cloned()
        else {
            return false;
        };
        let abs = rustcode_platform::file_uri_to_path(&tab.uri);
        let rel = rustcode_platform::path_strip_prefix(&abs, backend.root()).unwrap_or(abs);
        self.view
            .gutter_diff_peek
            .open_from_backend(backend.as_ref(), &rel, line_1based)
            .unwrap_or(false)
    }

    /// Handle actions emitted by `GutterDiffPeekView` (Stage Hunk / Revert Hunk / Close).
    pub(super) fn handle_gutter_diff_peek_action(&mut self, action: GutterDiffPeekAction) {
        match action {
            GutterDiffPeekAction::StageHunk { path, hunk_index } => {
                if let Some(backend) = self.view.scm_view.git_backend.clone() {
                    if let Err(err) = backend.stage_hunk(&path, hunk_index) {
                        self.view.scm_view.status_message = Some(err.to_string());
                    } else {
                        self.after_git_ref_mutation();
                        self.sync_active_editor_git_gutter();
                    }
                }
            }
            GutterDiffPeekAction::RevertHunk { .. } => {
                let active_text = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(EditorView::text);
                if let Some(text) = active_text {
                    if let Some(reverted) = self
                        .view
                        .gutter_diff_peek
                        .revert_active_hunk_in_text(&text)
                    {
                        if let Some(ed) = self.view.editor_area.active_editor_mut() {
                            replace_editor_buffer_text(ed, &reverted);
                        }
                        self.view.editor_area.sync_dirty_states();
                        self.sync_document_lifecycle();
                        self.sync_active_editor_git_gutter();
                    }
                }
            }
            GutterDiffPeekAction::NextChange { .. } | GutterDiffPeekAction::PrevChange { .. } => {}
            GutterDiffPeekAction::Close => {
                self.view.gutter_diff_peek.close();
            }
        }
    }

    /// Process extended M6.3 SCM actions queued on `ScmView`.
    pub(super) fn drain_scm_extended_actions(&mut self) {
        let Some(act) = self.view.scm_view.last_extended_action.take() else {
            return;
        };
        match act {
            ScmExtendedAction::SyncCompleted
            | ScmExtendedAction::PushCompleted(_)
            | ScmExtendedAction::PullCompleted(_)
            | ScmExtendedAction::FetchCompleted(_)
            | ScmExtendedAction::UndoLastCommit => {
                self.after_git_ref_mutation();
                self.sync_live_status_bar_items();
            }
            ScmExtendedAction::DiscardPendingConfirmation(pending) => {
                let (kind, confirm_btn) = if pending.is_untracked {
                    ("Delete untracked file", "Delete File")
                } else {
                    ("Discard changes in", "Discard Changes")
                };
                self.view.notifications.push_builtin_modal(
                    "builtin:scm.discardConfirm",
                    NotificationSeverity::Warning,
                    &format!("{kind} '{}'?", pending.path.display()),
                    Some("This action cannot be undone."),
                    &[confirm_btn, "Cancel"],
                );
            }
            ScmExtendedAction::DiscardCancelled(_) | ScmExtendedAction::ViewModeChanged(_) => {}
            ScmExtendedAction::RepositorySelected(_) => {
                self.invalidate_git_caches();
                self.view.sync_scm_status_bar();
                self.sync_live_status_bar_items();
                self.sync_active_editor_git_gutter();
            }
            ScmExtendedAction::InspectCommit { hash, .. } => {
                self.view.notifications.push_builtin_info(
                    "builtin:git.inspectCommit",
                    &format!("Commit {}", &hash[..hash.len().min(8)]),
                    &[],
                );
            }
            ScmExtendedAction::StageHunk { .. } | ScmExtendedAction::UnstageHunk { .. } => {
                self.after_git_ref_mutation();
                self.sync_active_editor_git_gutter();
            }
        }
    }

    /// Prompt the user for `GIT_ASKPASS` credentials via QuickInput (username + masked password)
    /// and re-run `op` using those credentials.
    pub(super) fn prompt_git_askpass_credentials(&mut self, op: PendingGitCredentialOp) {
        self.pending_git_credential_op = Some(op);
        self.pending_local_prompt = Some(PendingLocalPrompt::GitAskPassUsername);
        self.view.prompt_overlay.open_local_input_box(
            "local:git.askpass.user",
            Some("Git Credentials — Username".to_string()),
            Some("Enter Git username (or leave blank for token-only auth)".to_string()),
            Some("username".to_string()),
            self.cached_git_askpass
                .as_ref()
                .and_then(|c| c.username.clone()),
        );
    }

    /// Execute a Git network/credential operation with optional `GIT_ASKPASS` credentials.
    pub(super) fn execute_git_credential_op(
        &mut self,
        op: PendingGitCredentialOp,
        creds: Option<GitAskPassCredentials>,
    ) {
        let askpass = creds.or_else(|| self.cached_git_askpass.clone());
        let res: Result<String, String> = match op.clone() {
            PendingGitCredentialOp::Push => self
                .view
                .scm_view
                .push(&GitPushOptions {
                    askpass,
                    ..Default::default()
                })
                .map_err(|e| e.to_string()),
            PendingGitCredentialOp::Pull { rebase } => self
                .view
                .scm_view
                .pull(&GitPullOptions {
                    rebase,
                    askpass,
                    ..Default::default()
                })
                .map_err(|e| e.to_string()),
            PendingGitCredentialOp::Fetch => self
                .view
                .scm_view
                .fetch(&GitFetchOptions {
                    askpass,
                    ..Default::default()
                })
                .map_err(|e| e.to_string()),
            PendingGitCredentialOp::Sync { rebase } => {
                let backend = self.view.scm_view.git_backend.clone();
                match backend {
                    Some(b) => b
                        .sync(rebase, askpass.as_ref())
                        .map(|()| "Synchronized with remote.".to_string())
                        .map_err(|e| e.to_string()),
                    None => Err("No active Git repository.".to_string()),
                }
            }
            PendingGitCredentialOp::Publish => self
                .view
                .scm_view
                .publish_branch(Some("origin"), None, askpass.as_ref())
                .map_err(|e| e.to_string()),
            PendingGitCredentialOp::Clone { url, dest } => self
                .view
                .scm_view
                .clone_repository(&GitCloneOptions {
                    url,
                    destination: dest.clone(),
                    depth: None,
                    branch: None,
                    recursive: false,
                    askpass,
                })
                .map(|p| {
                    self.request_open_folder(&p);
                    format!("Cloned repository to {}", p.display())
                })
                .map_err(|e| e.to_string()),
        };

        match res {
            Ok(msg) => {
                self.after_git_ref_mutation();
                self.view.scm_view.refresh_graph_and_sync_status();
                self.sync_live_status_bar_items();
                if !msg.trim().is_empty() {
                    self.view.notifications.push_builtin_toast_with_source(
                        "builtin:git.op",
                        NotificationSeverity::Info,
                        &msg,
                        None,
                        Some("Git"),
                        &[],
                    );
                }
            }
            Err(err) => {
                let lower = err.to_ascii_lowercase();
                if (lower.contains("authentication")
                    || lower.contains("could not read username")
                    || lower.contains("could not read password")
                    || lower.contains("terminal prompts disabled"))
                    && self.pending_git_credential_op.is_none()
                {
                    self.prompt_git_askpass_credentials(op);
                } else {
                    self.view.scm_view.status_message = Some(err.clone());
                    self.view.notifications.push_builtin_toast_with_source(
                        "builtin:git.error",
                        NotificationSeverity::Error,
                        &err,
                        None,
                        Some("Git"),
                        &[],
                    );
                }
            }
        }
    }

    /// Dispatch all Phase 6 commands (M6.1 LSP, M6.2 Debug views, M6.3 Git & Merge Editor).
    pub(super) fn handle_phase6_command(&mut self, command_id: &str) -> bool {
        match command_id {
            // M6.1 LSP & Problems commands
            "editor.action.documentHighlights" => {
                if let (Some((uri, lang_id)), Some(pos)) = (
                    self.active_editor_uri_and_lang(),
                    self.view.editor_area.active_editor().map(EditorView::primary_position),
                ) {
                    if let (Some(bridge), Ok(handle)) = (
                        self.language_bridge.clone(),
                        tokio::runtime::Handle::try_current(),
                    ) {
                        let queue = Arc::clone(&self.pending_lsp_server_events);
                        handle.spawn(async move {
                            if let Ok(highlights) = bridge
                                .lsp_manager
                                .request_document_highlights(
                                    &uri,
                                    &lang_id,
                                    LspPosition::new(pos.line as u32, pos.column as u32),
                                )
                                .await
                            {
                                queue.lock().push(PendingLspServerEvent::DocumentHighlights {
                                    uri,
                                    highlights,
                                });
                            }
                        });
                    }
                }
            }
            "editor.action.linkedEditing" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(EditorView::primary_position)
                {
                    self.trigger_linked_editing_at(pos);
                }
            }
            "editor.action.pullDiagnostics" => {
                if let Some((uri, lang_id)) = self.active_editor_uri_and_lang() {
                    self.trigger_pull_diagnostics(&uri, &lang_id);
                    self.refresh_builtin_language_intel_for_uri(&uri);
                }
            }
            "workbench.actions.view.toggleProblemsViewMode" => {
                self.view.problems_panel.toggle_view_mode();
            }

            // M6.2 Debug views & restartFrame
            "workbench.action.debug.openDisassembly" => {
                let mem_ref = self
                    .view
                    .debug_sidebar
                    .session
                    .call_stack
                    .first()
                    .map(|f| format!("0x{:x}", f.id))
                    .unwrap_or_else(|| "0x0".to_string());
                self.open_disassembly_view(&mem_ref);
            }
            "workbench.action.debug.openMemoryView" => {
                self.open_memory_view("0x0");
            }
            "workbench.action.debug.restartFrame" => {
                if let Some(fid) = self.view.debug_sidebar.session.active_frame_id {
                    self.handle_debug_extended_action(DebugExtendedAction::RestartFrame {
                        frame_id: fid,
                    });
                }
            }

            // M6.3 Full Git Operations
            "git.push" => self.execute_git_credential_op(PendingGitCredentialOp::Push, None),
            "git.pushForce" => {
                if let Err(err) = self
                    .view
                    .scm_view
                    .push_force_with_lease(None, None, self.cached_git_askpass.clone())
                {
                    self.view.scm_view.status_message = Some(err.to_string());
                } else {
                    self.after_git_ref_mutation();
                }
            }
            "git.pull" => {
                self.execute_git_credential_op(PendingGitCredentialOp::Pull { rebase: false }, None)
            }
            "git.pullRebase" => {
                self.execute_git_credential_op(PendingGitCredentialOp::Pull { rebase: true }, None)
            }
            "git.fetch" => self.execute_git_credential_op(PendingGitCredentialOp::Fetch, None),
            "git.sync" => {
                self.execute_git_credential_op(PendingGitCredentialOp::Sync { rebase: false }, None)
            }
            "git.publish" => self.execute_git_credential_op(PendingGitCredentialOp::Publish, None),
            "git.clone" => {
                self.pending_local_prompt = Some(PendingLocalPrompt::GitCloneUrlInput);
                self.view.prompt_overlay.open_local_input_box(
                    "local:git.cloneUrl",
                    Some("Git: Clone Repository".to_string()),
                    Some("Provide repository URL".to_string()),
                    Some("https://github.com/user/repo.git".to_string()),
                    None,
                );
            }
            "git.enterCredentials" => {
                self.prompt_git_askpass_credentials(PendingGitCredentialOp::Fetch);
            }
            "git.addRemote" => {
                self.pending_local_prompt = Some(PendingLocalPrompt::GitAddRemoteNameInput);
                self.view.prompt_overlay.open_local_input_box(
                    "local:git.addRemoteName",
                    Some("Git: Add Remote".to_string()),
                    Some("Remote name".to_string()),
                    Some("origin".to_string()),
                    None,
                );
            }
            "git.removeRemote" => {
                let items: Vec<Value> = self
                    .view
                    .scm_view
                    .remotes
                    .iter()
                    .map(|r| json!({ "label": r.name, "description": r.fetch_url }))
                    .collect();
                if !items.is_empty() {
                    self.pending_local_prompt = Some(PendingLocalPrompt::GitRemoveRemotePick);
                    self.view.prompt_overlay.open_local_quick_pick(
                        "local:git.removeRemote",
                        Some("Git: Remove Remote".to_string()),
                        Some("Select a remote to remove".to_string()),
                        items,
                    );
                }
            }
            "git.undoCommit" => {
                if let Err(err) = self.view.scm_view.undo_last_commit() {
                    self.view.scm_view.status_message = Some(err.to_string());
                } else {
                    self.after_git_ref_mutation();
                }
            }
            "git.merge" => {
                let items: Vec<Value> = self
                    .view
                    .scm_view
                    .git_backend
                    .as_ref()
                    .and_then(|b| b.list_branches().ok())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|b| !b.is_current)
                    .map(|b| json!({ "label": b.name }))
                    .collect();
                if !items.is_empty() {
                    self.pending_local_prompt = Some(PendingLocalPrompt::GitMergeBranchPick);
                    self.view.prompt_overlay.open_local_quick_pick(
                        "local:git.merge",
                        Some("Git: Merge Branch".to_string()),
                        Some("Select a branch to merge".to_string()),
                        items,
                    );
                }
            }
            "git.mergeAbort" => {
                let _ = self.view.scm_view.merge_abort();
                self.after_git_ref_mutation();
            }
            "git.rebase" => {
                let items: Vec<Value> = self
                    .view
                    .scm_view
                    .git_backend
                    .as_ref()
                    .and_then(|b| b.list_branches().ok())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|b| !b.is_current)
                    .map(|b| json!({ "label": b.name }))
                    .collect();
                if !items.is_empty() {
                    self.pending_local_prompt = Some(PendingLocalPrompt::GitRebaseBranchPick);
                    self.view.prompt_overlay.open_local_quick_pick(
                        "local:git.rebase",
                        Some("Git: Rebase Branch".to_string()),
                        Some("Select upstream branch to rebase onto".to_string()),
                        items,
                    );
                }
            }
            "git.rebaseAbort" => {
                let _ = self.view.scm_view.rebase_abort();
                self.after_git_ref_mutation();
            }
            "git.rebaseContinue" => {
                let _ = self.view.scm_view.rebase_continue();
                self.after_git_ref_mutation();
            }
            "git.cherryPick" => {
                self.pending_local_prompt = Some(PendingLocalPrompt::GitCherryPickInput);
                self.view.prompt_overlay.open_local_input_box(
                    "local:git.cherryPick",
                    Some("Git: Cherry Pick".to_string()),
                    Some("Commit hash or ref".to_string()),
                    Some("HEAD~1".to_string()),
                    None,
                );
            }
            "git.revertCommit" => {
                self.pending_local_prompt = Some(PendingLocalPrompt::GitRevertCommitInput);
                self.view.prompt_overlay.open_local_input_box(
                    "local:git.revertCommit",
                    Some("Git: Revert Commit".to_string()),
                    Some("Commit hash or ref".to_string()),
                    Some("HEAD".to_string()),
                    None,
                );
            }
            "git.reset" => {
                self.pending_local_prompt = Some(PendingLocalPrompt::GitResetTargetInput);
                self.view.prompt_overlay.open_local_input_box(
                    "local:git.reset",
                    Some("Git: Reset (Mixed)".to_string()),
                    Some("Target ref (e.g. HEAD~1)".to_string()),
                    Some("HEAD".to_string()),
                    None,
                );
            }
            "git.bisectStart" => {
                let _ = self.view.scm_view.bisect_start(Some("HEAD"), &[]);
                self.after_git_ref_mutation();
            }
            "git.bisectGood" => {
                let _ = self.view.scm_view.bisect_good(None);
                self.after_git_ref_mutation();
            }
            "git.bisectBad" => {
                let _ = self.view.scm_view.bisect_bad(None);
                self.after_git_ref_mutation();
            }
            "git.bisectReset" => {
                let _ = self.view.scm_view.bisect_reset();
                self.after_git_ref_mutation();
            }
            "git.stageSelectedRanges" | "git.unstageSelectedRanges" => {
                let stage = command_id == "git.stageSelectedRanges";
                if let Some(tab) = self
                    .view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .cloned()
                {
                    enum SelectedRangeOutcome {
                        Updated,
                        NoChanges,
                        Error(String),
                    }
                    let outcome: Option<SelectedRangeOutcome> = if let Some(ed) =
                        self.view.editor_area.active_editor()
                    {
                        if (!rustcode_platform::is_file_uri(&tab.uri)
                            && (tab.uri.contains("://") || tab.uri.starts_with("untitled:")))
                            || self.view.scm_view.git_backend.is_none()
                        {
                            None
                        } else {
                            let mut selected_ranges: Vec<(usize, usize)> = Vec::new();
                            let mut line_set = std::collections::BTreeSet::new();
                            for sel in &ed.cursor_state.selections {
                                let start = sel.start();
                                let end = sel.end();
                                let end_zero = if end.line > start.line && end.column == 0 {
                                    end.line - 1
                                } else {
                                    end.line
                                };
                                selected_ranges.push((start.line + 1, end_zero + 1));
                                for ln in (start.line + 1)..=(end_zero + 1) {
                                    line_set.insert(ln);
                                }
                            }
                            let buffer_text = ed.text();
                            let lines: Vec<usize> = line_set.into_iter().collect();
                            let abs = rustcode_platform::file_uri_to_path(&tab.uri);
                            let rel = self
                                .view
                                .scm_view
                                .git_backend
                                .as_ref()
                                .and_then(|b| rustcode_platform::path_strip_prefix(&abs, b.root()))
                                .unwrap_or(abs);
                            Some(if stage {
                                match self.view.scm_view.stage_buffer_ranges(
                                    &rel,
                                    &buffer_text,
                                    &selected_ranges,
                                ) {
                                    Ok(true) => SelectedRangeOutcome::Updated,
                                    Ok(false) => SelectedRangeOutcome::NoChanges,
                                    Err(err) => SelectedRangeOutcome::Error(err.to_string()),
                                }
                            } else {
                                match self.view.scm_view.unstage_lines(&rel, &lines) {
                                    Ok(()) => SelectedRangeOutcome::Updated,
                                    Err(GitError::CommandFailed { ref stderr, .. })
                                        if stderr.contains("No staged diff found")
                                            || stderr.contains(
                                                "did not match any staged changed lines",
                                            ) =>
                                    {
                                        SelectedRangeOutcome::NoChanges
                                    }
                                    Err(err) => SelectedRangeOutcome::Error(err.to_string()),
                                }
                            })
                        }
                    } else if let Some(dv) = self.view.editor_area.diff_editors.get(&tab.uri) {
                        let cursor_line = dv.modified_cursor_position().line + 1;
                        let active_hunk = dv.active_hunk;
                        let modified_text = dv.modified_text.clone();
                        let cursor_in_active_hunk = active_hunk
                            .and_then(|idx| dv.model.hunks.get(idx))
                            .is_some_and(|h| {
                                let ln0 = cursor_line.saturating_sub(1);
                                let end0 = h.mod_end.max(h.mod_start.saturating_add(1));
                                ln0 >= h.mod_start && ln0 < end0
                            });
                        self.diff_backing_path(&tab.uri).map(|abs| {
                            let rel = self
                                .view
                                .scm_view
                                .git_backend
                                .as_ref()
                                .and_then(|b| rustcode_platform::path_strip_prefix(&abs, b.root()))
                                .unwrap_or(abs);
                            if stage {
                                if let Some(hunk_idx) =
                                    active_hunk.filter(|_| !cursor_in_active_hunk)
                                {
                                    match self.view.scm_view.stage_hunk(&rel, hunk_idx) {
                                        Ok(()) => SelectedRangeOutcome::Updated,
                                        Err(err) => SelectedRangeOutcome::Error(err.to_string()),
                                    }
                                } else {
                                    match self.view.scm_view.stage_buffer_ranges(
                                        &rel,
                                        &modified_text,
                                        &[(cursor_line, cursor_line)],
                                    ) {
                                        Ok(true) => SelectedRangeOutcome::Updated,
                                        Ok(false) => {
                                            if let Some(hunk_idx) = active_hunk {
                                                match self.view.scm_view.stage_hunk(&rel, hunk_idx)
                                                {
                                                    Ok(()) => SelectedRangeOutcome::Updated,
                                                    Err(_) => SelectedRangeOutcome::NoChanges,
                                                }
                                            } else {
                                                SelectedRangeOutcome::NoChanges
                                            }
                                        }
                                        Err(err) => SelectedRangeOutcome::Error(err.to_string()),
                                    }
                                }
                            } else {
                                let res = if let Some(hunk_idx) =
                                    active_hunk.filter(|_| !cursor_in_active_hunk)
                                {
                                    self.view.scm_view.unstage_hunk(&rel, hunk_idx)
                                } else {
                                    let line_res =
                                        self.view.scm_view.unstage_lines(&rel, &[cursor_line]);
                                    match (line_res, active_hunk) {
                                        (Err(_), Some(hunk_idx)) => {
                                            self.view.scm_view.unstage_hunk(&rel, hunk_idx)
                                        }
                                        (other, _) => other,
                                    }
                                };
                                match res {
                                    Ok(()) => SelectedRangeOutcome::Updated,
                                    Err(GitError::CommandFailed { ref stderr, .. })
                                        if stderr.contains("No staged diff")
                                            || stderr.contains(
                                                "did not match any staged changed lines",
                                            ) =>
                                    {
                                        SelectedRangeOutcome::NoChanges
                                    }
                                    Err(err) => SelectedRangeOutcome::Error(err.to_string()),
                                }
                            }
                        })
                    } else {
                        None
                    };
                    match outcome {
                        Some(SelectedRangeOutcome::Updated) => {
                            self.after_git_index_mutation();
                        }
                        Some(SelectedRangeOutcome::NoChanges) => {
                            let msg = "The selection range does not contain any changes.";
                            self.view.scm_view.status_message = Some(msg.to_string());
                            self.view.notifications.push_builtin_info(
                                if stage {
                                    "builtin:git.stageSelectedRanges"
                                } else {
                                    "builtin:git.unstageSelectedRanges"
                                },
                                msg,
                                &[],
                            );
                        }
                        Some(SelectedRangeOutcome::Error(err_msg)) => {
                            self.view.scm_view.status_message = Some(err_msg.clone());
                            self.view.notifications.push_builtin_toast(
                                if stage {
                                    "builtin:git.stageSelectedRanges.error"
                                } else {
                                    "builtin:git.unstageSelectedRanges.error"
                                },
                                NotificationSeverity::Error,
                                &err_msg,
                                None,
                                &[],
                            );
                        }
                        None => {}
                    }
                }
            }
            "git.submoduleUpdate" => {
                let _ = self.view.scm_view.submodule_update(true, true);
                self.after_git_ref_mutation();
            }
            "git.addWorktree" => {
                self.pending_local_prompt = Some(PendingLocalPrompt::GitAddWorktreePathInput);
                self.view.prompt_overlay.open_local_input_box(
                    "local:git.addWorktree",
                    Some("Git: Create Worktree".to_string()),
                    Some("Destination directory path".to_string()),
                    None,
                    None,
                );
            }
            "git.openGutterDiffPeek" => {
                let line_1based = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position().line + 1)
                    .unwrap_or(1);
                self.open_gutter_diff_peek_at_line(line_1based);
            }

            // M6.3 Editable 3-Way Merge Editor commands
            "merge-conflict.toggleBase" => {
                if let Some(mv) = self.view.editor_area.active_merge_editor_mut() {
                    mv.toggle_base_pane();
                }
            }
            "merge-conflict.compareWithBase" => {
                if let Some(mv) = self.view.editor_area.active_merge_editor_mut() {
                    mv.toggle_compare_with_base();
                }
            }
            "merge-conflict.resetConflict" => {
                if let Some(mv) = self.view.editor_area.active_merge_editor_mut() {
                    let cid = mv.model.active_conflict.unwrap_or(0);
                    let _ = mv.model.reset_conflict(cid);
                    mv.sync_result_editor_from_model();
                }
            }

            _ => return false,
        }
        true
    }

    /// Handle Phase 6 local prompts (`GIT_ASKPASS`, clone, add/remove remote, merge, rebase,
    /// cherry-pick, revert, reset, worktree, DAP `${input:...}`).
    pub(super) fn handle_phase6_local_prompt(
        &mut self,
        state: Option<PendingLocalPrompt>,
        act: PromptUiAction,
    ) -> bool {
        match act {
            PromptUiAction::SubmitQuickPick { value, .. } => {
                let label = value
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let picked_val = value
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or(&label)
                    .to_string();
                match state {
                    Some(PendingLocalPrompt::GitRemoveRemotePick) => {
                        let _ = self.view.scm_view.remove_remote(&label);
                        self.after_git_ref_mutation();
                        true
                    }
                    Some(PendingLocalPrompt::GitMergeBranchPick) => {
                        let _ = self.view.scm_view.merge(&label, &GitMergeOptions::default());
                        self.after_git_ref_mutation();
                        true
                    }
                    Some(PendingLocalPrompt::GitRebaseBranchPick) => {
                        let _ = self
                            .view
                            .scm_view
                            .rebase(&label, &GitRebaseOptions::default());
                        self.after_git_ref_mutation();
                        true
                    }
                    Some(PendingLocalPrompt::DapInputValue { input_id }) => {
                        self.complete_dap_input_step(&input_id, picked_val);
                        true
                    }
                    _ => false,
                }
            }
            PromptUiAction::SubmitInputBox { value, .. } => {
                let trimmed = value.trim().to_string();
                match state {
                    Some(PendingLocalPrompt::GitAskPassUsername) => {
                        self.pending_local_prompt = Some(PendingLocalPrompt::GitAskPassPassword {
                            username: trimmed,
                        });
                        self.view.prompt_overlay.open_local_input_box(
                            "local:git.askpass.pass",
                            Some("Git Credentials — Password / Token".to_string()),
                            Some("Enter Git password or personal access token".to_string()),
                            None,
                            None,
                        );
                        self.view.prompt_overlay.set_password_mode(true);
                        true
                    }
                    Some(PendingLocalPrompt::GitAskPassPassword { username }) => {
                        let creds = GitAskPassCredentials {
                            username: (!username.is_empty()).then_some(username),
                            password: value.clone(),
                        };
                        self.cached_git_askpass = Some(creds.clone());
                        if let Some(op) = self.pending_git_credential_op.take() {
                            self.execute_git_credential_op(op, Some(creds));
                        }
                        true
                    }
                    Some(PendingLocalPrompt::GitCloneUrlInput) => {
                        if !trimmed.is_empty() {
                            let repo_name = trimmed
                                .trim_end_matches('/')
                                .rsplit('/')
                                .next()
                                .unwrap_or("repo")
                                .trim_end_matches(".git");
                            let parent = self
                                .file_dialog_backend
                                .pick_open_folder(&FileDialogOptions {
                                    title: Some("Select Clone Destination".to_string()),
                                    ..Default::default()
                                })
                                .or_else(|| {
                                    self.view.workspace.folders().first().map(|f| f.path.clone())
                                })
                                .unwrap_or_else(std::env::temp_dir);
                            let dest = parent.join(repo_name);
                            self.execute_git_credential_op(
                                PendingGitCredentialOp::Clone { url: trimmed, dest },
                                None,
                            );
                        }
                        true
                    }
                    Some(PendingLocalPrompt::GitAddRemoteNameInput) => {
                        if !trimmed.is_empty() {
                            self.pending_local_prompt =
                                Some(PendingLocalPrompt::GitAddRemoteUrlInput { name: trimmed });
                            self.view.prompt_overlay.open_local_input_box(
                                "local:git.addRemoteUrl",
                                Some("Git: Remote URL".to_string()),
                                Some("Enter remote URL".to_string()),
                                Some("https://github.com/user/repo.git".to_string()),
                                None,
                            );
                        }
                        true
                    }
                    Some(PendingLocalPrompt::GitAddRemoteUrlInput { name }) => {
                        if !trimmed.is_empty() {
                            let _ = self.view.scm_view.add_remote(&name, &trimmed);
                            self.after_git_ref_mutation();
                        }
                        true
                    }
                    Some(PendingLocalPrompt::GitCherryPickInput) => {
                        if !trimmed.is_empty() {
                            let _ = self.view.scm_view.cherry_pick(&trimmed);
                            self.after_git_ref_mutation();
                        }
                        true
                    }
                    Some(PendingLocalPrompt::GitRevertCommitInput) => {
                        if !trimmed.is_empty() {
                            let _ = self.view.scm_view.revert(&trimmed, false);
                            self.after_git_ref_mutation();
                        }
                        true
                    }
                    Some(PendingLocalPrompt::GitResetTargetInput) => {
                        if !trimmed.is_empty() {
                            let _ = self.view.scm_view.reset(&trimmed, GitResetMode::Mixed);
                            self.after_git_ref_mutation();
                        }
                        true
                    }
                    Some(PendingLocalPrompt::GitAddWorktreePathInput) => {
                        if !trimmed.is_empty() {
                            let _ = self.view.scm_view.add_worktree(
                                Path::new(&trimmed),
                                "HEAD",
                                false,
                            );
                            self.after_git_ref_mutation();
                        }
                        true
                    }
                    Some(PendingLocalPrompt::DapInputValue { input_id }) => {
                        self.complete_dap_input_step(&input_id, value);
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn complete_dap_input_step(&mut self, input_id: &str, value: String) {
        if let Some(pending) = self.pending_dap_input_launch.as_mut() {
            pending.resolved_inputs.insert(input_id.to_string(), value);
            if !pending.remaining_inputs.is_empty() {
                pending.remaining_inputs.remove(0);
            }
        }
        if !self.prompt_next_dap_input() {
            self.pending_debug_start = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::problems::ProblemsViewMode;
    use rustcode_protocols::dap::{
        CompoundConfigRef, CompoundConfiguration, DapCompletionItem, DapCompletionItemType,
        DisassembledInstruction, EvaluateResponseBody, ReadMemoryResponseBody,
        RunInTerminalRequestArguments, Scope, StackFrame, StartDebuggingRequestArguments, Variable,
    };
    use rustcode_protocols::lsp::{
        CallHierarchyItem, FoldingRange as ProtocolFoldingRange, SymbolInformation, SymbolKind,
        WorkDoneProgressBegin,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_phase6_temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rustcode_w3a_p6_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_phase6_m61_lsp_server_events_builtin_offline_languages_hierarchy_and_problems() {
        let mut win = WorkbenchWindow::default();

        // 1. Offline BuiltinLanguageService for JSON (diagnostics) & HTML (Emmet completions)
        win.open_file("file:///bad.json", "bad.json", "{ \"a\": 1, }", false);
        win.refresh_builtin_language_intel_for_uri("file:///bad.json");
        assert!(win.view.problems_panel.total_count() > 0);

        win.open_file("file:///index.html", "index.html", "div>p", false);
        win.trigger_builtin_completions_fallback(
            "file:///index.html",
            "html",
            Position::new(0, 5),
            None,
        );
        let html_ed = win.view.editor_area.active_editor().unwrap();
        assert!(html_ed.autocomplete.is_visible);

        // 2. Drain LSP Server->Client events (Progress, ShowMessage, LogMessage, Stderr,
        //    FoldingRanges, LinkedEditing, WorkspaceSymbols, PeekCallHierarchy)
        win.open_file(
            "file:///srv.rs",
            "srv.rs",
            "fn foo() {\n    let x = 1;\n}\n",
            false,
        );
        {
            let mut q = win.pending_lsp_server_events.lock();
            q.push(PendingLspServerEvent::Progress {
                language_id: "rust".to_string(),
                token: "tok-1".to_string(),
                value: WorkDoneProgressValue::Begin(WorkDoneProgressBegin {
                    title: "Indexing".to_string(),
                    cancellable: Some(false),
                    message: Some("10%".to_string()),
                    percentage: Some(10),
                }),
            });
            q.push(PendingLspServerEvent::ShowMessage {
                language_id: "rust".to_string(),
                typ: MessageType::Warning,
                message: "Server warning".to_string(),
            });
            q.push(PendingLspServerEvent::LogMessage {
                language_id: "rust".to_string(),
                typ: MessageType::Error,
                message: "Server log err".to_string(),
            });
            q.push(PendingLspServerEvent::Stderr {
                language_id: "rust".to_string(),
                line: "stderr detail".to_string(),
            });
            q.push(PendingLspServerEvent::FoldingRanges {
                uri: "file:///srv.rs".to_string(),
                ranges: vec![ProtocolFoldingRange {
                    start_line: 0,
                    start_character: None,
                    end_line: 2,
                    end_character: None,
                    kind: Some("region".to_string()),
                    collapsed_text: None,
                }],
            });
            q.push(PendingLspServerEvent::LinkedEditing {
                uri: "file:///srv.rs".to_string(),
                ranges: vec![
                    LspRange::new(LspPosition::new(0, 3), LspPosition::new(0, 6)),
                    LspRange::new(LspPosition::new(1, 8), LspPosition::new(1, 9)),
                ],
            });
            q.push(PendingLspServerEvent::WorkspaceSymbols {
                symbols: vec![SymbolInformation {
                    name: "MyLiveSymbol".to_string(),
                    kind: SymbolKind::Function,
                    tags: None,
                    location: LspLocation {
                        uri: "file:///srv.rs".to_string(),
                        range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 6)),
                    },
                    container_name: None,
                    deprecated: None,
                }],
            });
            q.push(PendingLspServerEvent::PeekCallHierarchy {
                anchor_line: 0,
                mode: HierarchyMode::CallIncoming,
                root: Some(CallHierarchyItem {
                    name: "foo".to_string(),
                    kind: SymbolKind::Function,
                    tags: None,
                    detail: None,
                    uri: "file:///srv.rs".to_string(),
                    range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(2, 1)),
                    selection_range: LspRange::new(LspPosition::new(0, 3), LspPosition::new(0, 6)),
                    data: None,
                }),
                incoming: Vec::new(),
                outgoing: Vec::new(),
            });
        }
        assert!(win.drain_lsp_server_events());

        let out_lines = &win
            .view
            .output_panel
            .channels
            .iter()
            .find(|c| c.id == "lsp:rust")
            .unwrap()
            .lines;
        assert!(out_lines.iter().any(|l| l.contains("[Error] Server log err")));
        assert!(out_lines.iter().any(|l| l.contains("[stderr] stderr detail")));
        assert!(win.view.peek_hierarchy.is_open);
        assert_eq!(win.cached_lsp_workspace_symbols.len(), 1);

        // 3. Problems panel Tree/Table toggle & Copy action
        assert!(win.handle_workbench_command("workbench.actions.view.toggleProblemsViewMode"));
        assert_eq!(win.view.problems_panel.view_mode, ProblemsViewMode::Table);
        win.handle_problems_action(ProblemsAction::CopyMessage("err text".to_string()));
        assert_eq!(win.clipboard_backend.read_text().unwrap(), "err text");
    }

    #[test]
    fn test_phase6_m62_dap_reverse_requests_inputs_compounds_watch_inline_disasm_memory() {
        let mut win = WorkbenchWindow::default();
        win.open_file(
            "file:///dbg.rs",
            "dbg.rs",
            "let count = 7;\nprintln!(\"{count}\");\n",
            false,
        );

        // 1. Reverse requests: `runInTerminal` -> real TerminalPanelView, `startDebugging` -> child session
        win.view
            .debug_sidebar
            .pending_bridge_events
            .lock()
            .push(DapBridgeEvent::RunInTerminal(RunInTerminalRequestArguments {
                kind: Some("integrated".to_string()),
                title: Some("Node Target".to_string()),
                cwd: String::new(),
                args: vec!["echo".to_string(), "hi".to_string()],
                env: None,
                args_can_be_interpreted_by_shell: Some(true),
            }));
        win.view
            .debug_sidebar
            .pending_bridge_events
            .lock()
            .push(DapBridgeEvent::StartDebugging(
                StartDebuggingRequestArguments {
                    configuration: json!({ "name": "Worker Child", "type": "pwa-node" })
                        .as_object()
                        .unwrap()
                        .clone(),
                    request: "attach".to_string(),
                },
            ));

        // 2. Async DAP results: WatchEval, HoverEval, ConsoleCompletions, Disassembly, MemoryRead
        let watch_id = win
            .view
            .debug_sidebar
            .watch
            .add_expression("count + 1")
            .unwrap();
        {
            let mut q = win.pending_dap_async_results.lock();
            q.push(PendingDapAsyncResult::WatchEval {
                id: watch_id,
                result: Ok(EvaluateResponseBody {
                    result: "8".to_string(),
                    type_name: Some("i32".to_string()),
                    variables_reference: 0,
                }),
            });
            q.push(PendingDapAsyncResult::HoverEval {
                expression: "count".to_string(),
                anchor: rustcode_platform::render::Point::new(100.0, 80.0),
                body: EvaluateResponseBody {
                    result: "7".to_string(),
                    type_name: Some("i32".to_string()),
                    variables_reference: 0,
                },
            });
            q.push(PendingDapAsyncResult::ConsoleCompletions {
                items: vec![DapCompletionItem {
                    label: "count".to_string(),
                    text: Some("count".to_string()),
                    sort_text: None,
                    detail: None,
                    item_type: Some(DapCompletionItemType::Variable),
                    start: None,
                    length: None,
                    selection_start: None,
                    selection_length: None,
                }],
            });
            q.push(PendingDapAsyncResult::Disassembly {
                memory_reference: "0x1000".to_string(),
                instructions: vec![DisassembledInstruction {
                    address: "0x1000".to_string(),
                    instruction_bytes: Some("90".to_string()),
                    instruction: "nop".to_string(),
                    symbol: Some("main".to_string()),
                    location: None,
                    line: Some(1),
                    column: None,
                    end_line: None,
                    end_column: None,
                }],
            });
            q.push(PendingDapAsyncResult::MemoryRead {
                memory_reference: "0x2000".to_string(),
                response: ReadMemoryResponseBody {
                    address: "0x2000".to_string(),
                    unreadable_bytes: None,
                    data: Some("SGVsbG8=".to_string()),
                },
            });
        }

        // Also simulate paused session so inline debug values render as editor inlay hints!
        win.view.debug_sidebar.session.is_active = true;
        win.view.debug_sidebar.session.is_paused = true;
        win.view.debug_sidebar.session.active_frame_id = Some(1);
        win.view.debug_sidebar.session.call_stack = vec![StackFrame {
            id: 1,
            name: "main".to_string(),
            source: Some(rustcode_protocols::dap::Source {
                name: Some("dbg.rs".to_string()),
                path: Some("file:///dbg.rs".to_string()),
                source_reference: None,
            }),
            line: 2,
            column: 1,
        }];
        win.view.debug_sidebar.session.scopes = vec![Scope {
            name: "Locals".to_string(),
            variables_reference: 10,
            expensive: false,
            named_variables: None,
            indexed_variables: None,
        }];
        win.view.debug_sidebar.session.variables.insert(
            10,
            vec![Variable {
                name: "count".to_string(),
                value: "7".to_string(),
                type_name: Some("i32".to_string()),
                variables_reference: 0,
                evaluate_name: Some("count".to_string()),
            }],
        );
        // Seed an unrelated LSP inlay hint BEFORE pausing to verify inline debug values NEVER clobber it!
        let lsp_hint = EditorInlayHint {
            position: Position::new(0, 12),
            label: ": i32".to_string(),
            is_type: true,
            padding_left: false,
            padding_right: false,
            tooltip: Some("LSP type hint".to_string()),
            color_swatch: None,
        };
        win.view
            .editor_area
            .editors
            .get_mut("file:///dbg.rs")
            .unwrap()
            .set_inlay_hints(vec![lsp_hint.clone()]);

        assert!(win.poll_dap_extended());
        assert!(!win.view.terminal_panel.manager.terminals().is_empty());
        assert!(win
            .view
            .debug_sidebar
            .session
            .sessions
            .iter()
            .any(|s| s.name == "Worker Child"));
        assert_eq!(
            win.view.debug_sidebar.watch.expressions[0].value.as_deref(),
            Some("8")
        );
        assert!(win.view.debug_hover.is_visible);
        assert!(!win.view.debug_console.completions.is_empty());
        assert!(win
            .view
            .disassembly_views
            .contains_key("debug-disassembly://0x1000"));
        assert!(win.view.memory_views.contains_key("debug-memory://0x2000"));
        {
            let ed = win.view.editor_area.editors.get("file:///dbg.rs").unwrap();
            let debug_decs = ed.decorations_for_type(DEBUG_INLINE_VALUES_DECORATION_KEY);
            assert!(
                !debug_decs.is_empty(),
                "inline debug values must render via dedicated debug.inlineValues decorations"
            );
            assert_eq!(
                ed.inlay_hints,
                vec![lsp_hint.clone()],
                "inline debug values must NEVER clobber LSP inlay_hints"
            );
        }
        assert!(win.inline_debug_values_cache.is_some());

        // Resuming / stopping clears debug.inlineValues decorations while preserving LSP inlay_hints!
        win.view.debug_sidebar.session.is_paused = false;
        let _ = win.poll_dap_extended();
        {
            let ed = win.view.editor_area.editors.get("file:///dbg.rs").unwrap();
            assert!(
                ed.decorations_for_type(DEBUG_INLINE_VALUES_DECORATION_KEY)
                    .is_empty(),
                "debug inline values must clear on resume/stop"
            );
            assert_eq!(
                ed.inlay_hints,
                vec![lsp_hint],
                "LSP inlay_hints must remain intact after debug resume/stop"
            );
        }
        assert!(win.inline_debug_values_cache.is_none());

        // 3. Compound launch & `${input:...}` QuickInput flow
        win.view.debug_sidebar.launch_configurations = vec![LaunchConfiguration {
            name: "Server".to_string(),
            adapter_type: "pwa-node".to_string(),
            request: "launch".to_string(),
            program: Some("${input:entry}".to_string()),
            args: Vec::new(),
            cwd: None,
            env: HashMap::new(),
            stop_on_entry: None,
            pre_launch_task: None,
            extra: serde_json::Map::new(),
        }];
        win.view.debug_sidebar.launch_compounds = vec![CompoundConfiguration {
            name: "Full Stack".to_string(),
            configurations: vec![CompoundConfigRef::Name("Server".to_string())],
            stop_all: true,
            pre_launch_task: None,
            presentation: None,
        }];
        assert!(win.start_debug_compound_sync("Full Stack"));
        assert!(win.pending_debug_start);

        win.pending_debug_start = false;
        win.pending_dap_input_launch = Some(PendingDapInputLaunch {
            config: win.view.debug_sidebar.launch_configurations[0].clone(),
            remaining_inputs: vec![LaunchInput::PromptString {
                id: "entry".to_string(),
                description: Some("Entry file".to_string()),
                default: Some("index.js".to_string()),
                password: false,
            }],
            resolved_inputs: HashMap::new(),
            post_debug_task: None,
        });
        assert!(win.prompt_next_dap_input());
        let state = win.pending_local_prompt.take();
        assert!(win.handle_phase6_local_prompt(
            state,
            PromptUiAction::SubmitInputBox {
                id: "local:dap.input.entry".to_string(),
                value: "app.js".to_string(),
            }
        ));
        assert!(win.pending_debug_start);
        assert_eq!(
            win.pending_dap_input_launch
                .as_ref()
                .unwrap()
                .resolved_inputs
                .get("entry")
                .map(String::as_str),
            Some("app.js")
        );
    }

    #[test]
    fn test_phase6_m63_git_ops_askpass_gutter_peek_and_editable_3way_merge() {
        let dir = make_phase6_temp_dir("git_merge");
        // Initialize a real Git repo with 2 commits so gutter diff, peek, stage lines & undo commit work live
        let run_git = |args: &[&str]| -> bool {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "tester@example.com")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "tester@example.com")
                .status()
                .is_ok_and(|s| s.success())
        };
        if !run_git(&["init"]) {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let tracked = dir.join("code.rs");
        std::fs::write(&tracked, "fn one() {}\nfn two() {}\n").unwrap();
        assert!(run_git(&["add", "."]));
        assert!(run_git(&["commit", "-m", "initial"]));
        std::fs::write(&tracked, "fn one() {}\nfn two() {}\nfn three() {}\n").unwrap();
        assert!(run_git(&["add", "."]));
        assert!(run_git(&["commit", "-m", "second"]));

        // Modify line 2 in working tree so gutter diff & peek trigger
        std::fs::write(
            &tracked,
            "fn one() {}\nfn two_modified() {}\nfn three() {}\n",
        )
        .unwrap();

        let mut win = WorkbenchWindow::default();
        win.set_local_history_root(dir.join(".local-history"));
        win.open_workspace(&dir);
        assert!(win.view.scm_view.is_repo_active());
        assert!(win.open_path(&tracked, false));
        win.sync_active_editor_git_gutter();
        assert!(!win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .git_diff_lines
            .is_empty());

        // Open GutterDiffPeekView on modified line 2
        win.open_gutter_diff_peek_at_line(2);
        assert!(win.view.gutter_diff_peek.is_open);

        // GIT_ASKPASS prompt chain sets password mode and caches credentials
        assert!(win.handle_workbench_command("git.enterCredentials"));
        let st1 = win.pending_local_prompt.take();
        assert!(win.handle_phase6_local_prompt(
            st1,
            PromptUiAction::SubmitInputBox {
                id: "local:git.askpass.user".to_string(),
                value: "alice".to_string(),
            }
        ));
        // Clear pending op before submitting password so it doesn't invoke network `git fetch`
        win.pending_git_credential_op = None;
        let st2 = win.pending_local_prompt.take();
        assert!(win.handle_phase6_local_prompt(
            st2,
            PromptUiAction::SubmitInputBox {
                id: "local:git.askpass.pass".to_string(),
                value: "s3cr3t".to_string(),
            }
        ));
        assert_eq!(
            win.cached_git_askpass
                .as_ref()
                .and_then(|c| c.username.as_deref()),
            Some("alice")
        );

        // Undo Last Commit (soft reset HEAD~1)
        assert!(win.handle_workbench_command("git.undoCommit"));

        // Editable 3-Way MergeEditorView: open conflict, toggle Base, edit result, save!
        let conflict_file = dir.join("conflict.rs");
        let conflict_src =
            "top\n<<<<<<< HEAD\ncurrent_val\n=======\nincoming_val\n>>>>>>> feat\nbottom\n";
        std::fs::write(&conflict_file, conflict_src).unwrap();
        let merge_uri = "merge://conflict.rs";
        let merge_model = crate::merge_editor::MergeEditorModel::from_conflict_text(
            conflict_file.clone(),
            "conflict.rs",
            conflict_src,
        );
        let merge_view = crate::merge_editor::MergeEditorView::new(merge_model);
        win.view
            .editor_area
            .open_merge_editor(merge_uri, "conflict.rs", merge_view);
        assert!(win.handle_workbench_command("merge-conflict.toggleBase"));
        {
            let mv = win.view.editor_area.merge_editors.get_mut(merge_uri).unwrap();
            assert!(mv.show_base);
            *mv.result_editor.buffer.write() =
                rustcode_editor::PieceTable::from_str("top\nresolved_by_hand\nbottom\n");
        }
        assert!(win.save_active_file());
        assert_eq!(
            std::fs::read_to_string(&conflict_file).unwrap(),
            "top\nresolved_by_hand\nbottom\n"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase6_scm_discard_modal_confirm_and_merge_editor_reconcile_and_sync() {
        let dir = make_phase6_temp_dir("discard_and_merge");
        let run_git = |args: &[&str]| -> bool {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "tester@example.com")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "tester@example.com")
                .status()
                .is_ok_and(|s| s.success())
        };
        if !run_git(&["init"]) {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let tracked = dir.join("a.txt");
        std::fs::write(&tracked, "committed_original\n").unwrap();
        assert!(run_git(&["add", "."]));
        assert!(run_git(&["commit", "-m", "initial"]));

        // Modify tracked file on disk
        std::fs::write(&tracked, "dirty_working_tree\n").unwrap();

        let mut win = WorkbenchWindow::default();
        win.set_local_history_root(dir.join(".local-history"));
        win.open_workspace(&dir);
        assert!(win.view.scm_view.is_repo_active());

        // 1. Confirmed discard flow via `builtin:scm.discardConfirm` modal + NotificationUiAction
        win.view
            .scm_view
            .request_discard(PathBuf::from("a.txt"), false);
        win.drain_scm_extended_actions();
        assert!(win.view.notifications.has_modal());
        win.handle_notification_action(NotificationUiAction::SelectAction {
            id: "builtin:scm.discardConfirm".to_string(),
            action_title: "Discard Changes".to_string(),
        });
        assert_eq!(
            std::fs::read_to_string(&tracked).unwrap().trim(),
            "committed_original",
            "Confirming builtin:scm.discardConfirm modal must revert the modified file"
        );

        // 2. Complete Merge preserves manual edits typed into `result_editor` (reconciles first!)
        let merge_file_1 = dir.join("merge_manual.rs");
        let conflict_src =
            "top\n<<<<<<< HEAD\ncurrent_val\n=======\nincoming_val\n>>>>>>> feat\nbottom\n";
        std::fs::write(&merge_file_1, conflict_src).unwrap();
        let merge_uri_1 = "merge://merge_manual.rs";
        let model_1 = crate::merge_editor::MergeEditorModel::from_conflict_text(
            merge_file_1.clone(),
            "merge_manual.rs",
            conflict_src,
        );
        win.view.editor_area.open_merge_editor(
            merge_uri_1,
            "merge_manual.rs",
            crate::merge_editor::MergeEditorView::new(model_1),
        );
        {
            let mv = win
                .view
                .editor_area
                .active_merge_editor_mut()
                .expect("active merge editor");
            *mv.result_editor.buffer.write() =
                rustcode_editor::PieceTable::from_str("top\nmanual_hand_edit\nbottom\n");
        }
        win.handle_merge_command("mergeEditor.acceptMerge", None);
        assert_eq!(
            std::fs::read_to_string(&merge_file_1).unwrap(),
            "top\nmanual_hand_edit\nbottom\n",
            "complete_active_merge_editor must reconcile manual edits before complete_merge()"
        );

        // 3. `merge-conflict.accept.*` commands sync `result_editor` immediately so Ctrl+S saves resolved text!
        let merge_file_2 = dir.join("merge_cmd.rs");
        std::fs::write(&merge_file_2, conflict_src).unwrap();
        let merge_uri_2 = "merge://merge_cmd.rs";
        let model_2 = crate::merge_editor::MergeEditorModel::from_conflict_text(
            merge_file_2.clone(),
            "merge_cmd.rs",
            conflict_src,
        );
        win.view.editor_area.open_merge_editor(
            merge_uri_2,
            "merge_cmd.rs",
            crate::merge_editor::MergeEditorView::new(model_2),
        );
        win.handle_merge_command("merge-conflict.accept.incoming", Some(0));
        {
            let mv = win.view.editor_area.active_merge_editor().unwrap();
            assert_eq!(
                mv.result_editor.text(),
                "top\nincoming_val\nbottom\n",
                "merge-conflict.accept.incoming must immediately sync result_editor"
            );
        }
        assert!(win.save_active_file());
        assert_eq!(
            std::fs::read_to_string(&merge_file_2).unwrap(),
            "top\nincoming_val\nbottom\n"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase6_document_highlights_peek_hierarchy_switch_mode_and_large_file_guards() {
        let mut win = WorkbenchWindow::default();
        let uri = "file:///workspace/hl.rs";
        win.open_file(uri, "hl.rs", "let x = 1;\nlet y = x + 2;\n", false);

        // 1. DocumentHighlights queued via PendingLspServerEvent render via `lsp.documentHighlights`
        win.pending_lsp_server_events
            .lock()
            .push(PendingLspServerEvent::DocumentHighlights {
                uri: uri.to_string(),
                highlights: vec![
                    DocumentHighlight {
                        range: LspRange::new(LspPosition::new(0, 4), LspPosition::new(0, 5)),
                        kind: Some(DocumentHighlightKind::Write),
                    },
                    DocumentHighlight {
                        range: LspRange::new(LspPosition::new(1, 8), LspPosition::new(1, 9)),
                        kind: Some(DocumentHighlightKind::Read),
                    },
                ],
            });
        assert!(win.poll_runtime_events_reporting_change());
        {
            let ed = win.view.editor_area.editors.get(uri).unwrap();
            let decs = ed.decorations_for_type(LSP_DOCUMENT_HIGHLIGHTS_DECORATION_KEY);
            assert_eq!(decs.len(), 2);
            assert_eq!(
                decs[0].range,
                Range::new(Position::new(0, 4), Position::new(0, 5))
            );
            assert_eq!(
                decs[1].range,
                Range::new(Position::new(1, 8), Position::new(1, 9))
            );
            // Write highlight has a border while Read does not
            assert!(decs[0]
                .render_options_override
                .as_ref()
                .and_then(|o| o.border_color)
                .is_some());
            assert!(decs[1]
                .render_options_override
                .as_ref()
                .and_then(|o| o.border_color)
                .is_none());
        }

        // 2. PeekHierarchyAction::SwitchMode preserves root item's exact selection_range.start (line AND column)
        //    and routes TypeSupertypes/TypeSubtypes cleanly without panicking or losing column offset!
        let type_root = TypeHierarchyItem {
            name: "Widget".to_string(),
            kind: rustcode_protocols::lsp::SymbolKind::Struct,
            tags: None,
            detail: None,
            uri: uri.to_string(),
            range: LspRange::new(LspPosition::new(7, 0), LspPosition::new(12, 1)),
            selection_range: LspRange::new(LspPosition::new(7, 14), LspPosition::new(7, 20)),
            data: None,
        };
        win.view.peek_hierarchy.open_type_hierarchy(
            7,
            HierarchyMode::TypeSupertypes,
            type_root,
            Vec::new(),
        );
        assert_eq!(
            win.peek_hierarchy_switch_position(),
            Position::new(7, 14),
            "SwitchMode must preserve root item selection_range.start column instead of 0"
        );
        // Dispatching SwitchMode for both Type and Call modes executes cleanly
        win.handle_peek_hierarchy_action(PeekHierarchyAction::SwitchMode(
            HierarchyMode::TypeSubtypes,
        ));
        win.handle_peek_hierarchy_action(PeekHierarchyAction::SwitchMode(
            HierarchyMode::CallOutgoing,
        ));

        // 3. Large-file guards on offline BuiltinLanguageService paths skip full-buffer copies
        let big_json_uri = "file:///workspace/huge.json";
        win.open_file(big_json_uri, "huge.json", "{ broken json content !!!", false);
        if let Some(ed) = win.view.editor_area.editors.get_mut(big_json_uri) {
            ed.large_file_byte_threshold = 4;
            assert!(ed.is_large_file());
        }
        win.view.update_problems(big_json_uri, Vec::new());
        win.refresh_builtin_language_intel_for_uri(big_json_uri);
        assert!(
            win.view
                .problems_panel
                .filtered_files()
                .get(big_json_uri)
                .is_none_or(Vec::is_empty),
            "large JSON file must skip offline builtin diagnostics"
        );
        win.trigger_builtin_completions_fallback(big_json_uri, "json", Position::new(0, 2), None);
        win.trigger_builtin_hover_fallback(big_json_uri, "json", Position::new(0, 2));

        let big_html_uri = "file:///workspace/huge.html";
        win.open_file(big_html_uri, "huge.html", "<div><span>hi</span></div>", false);
        if let Some(ed) = win.view.editor_area.editors.get_mut(big_html_uri) {
            ed.large_file_byte_threshold = 4;
            assert!(ed.is_large_file());
        }
        win.trigger_linked_editing_at(Position::new(0, 2));
        assert!(
            win.view
                .editor_area
                .editors
                .get(big_html_uri)
                .unwrap()
                .linked_editing_ranges
                .is_empty(),
            "large HTML file must skip offline linked-editing scan"
        );
    }
}
