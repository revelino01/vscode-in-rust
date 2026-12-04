//! `rustcode-protocols` — Layer 5: LSP, DAP, and Git SCM Protocol Definitions.

pub mod codec;
pub mod dap;
pub mod git;
pub mod lsp;

pub use codec::{decode_framed_message, encode_framed_message, CodecError};
pub use dap::{
    launch_dap_for_config, launch_js_debug, resolve_js_debug_adapter, Breakpoint, Capabilities,
    CompoundConfiguration, ContinuedEventBody, DapClient, DapError, DapEvent, DapEventListener,
    DapMessage, InitializeRequestArguments, JsDebugAdapterKind, JsDebugResolution,
    JsDebugSearchOptions, LaunchInput, OutputEventBody, RunInTerminalRequestArguments,
    RunInTerminalResponseBody, Scope, Source, SourceBreakpoint, StackFrame,
    StartDebuggingRequestArguments, StderrEventBody, StoppedEventBody, Thread, Variable,
};
pub use git::{
    build_selected_lines_patch, build_single_hunk_patch, clone_repo, discover_repos,
    extract_gutter_changes, format_relative_time, format_relative_time_now,
    parse_for_each_ref_branches, parse_git_blame_porcelain, parse_git_commit_graph,
    parse_git_remotes, parse_git_stash_list, parse_git_submodules, parse_git_tags,
    parse_git_worktrees, parse_unified_diff, BlameLine, BranchInfo, CommitInfo, GitAheadBehind,
    GitAskPassCredentials, GitAskPassGuard, GitBackend, GitBranchEntry, GitCliBackend,
    GitCloneOptions, GitCloneProgress, GitCommitOptions, GitDiffFile, GitDiffHunk, GitDiffLine,
    GitDiffLineKind, GitError, GitFetchOptions, GitGraphCommit, GitGutterChange,
    GitGutterChangeKind, GitMergeOptions, GitPullOptions, GitPushOptions, GitRebaseOptions,
    GitRemote, GitResetMode, GitStashEntry, GitStatusEntry, GitStatusKind, GitStatusSnapshot,
    GitSubmoduleEntry, GitSubmoduleStatus, GitTagEntry, GitWorktreeEntry, InMemoryGitBackend,
    ScmRepository,
};

#[cfg(test)]
mod tests {
    use super::*;
    use git::*;
    use lsp::*;

    #[test]
    fn test_lsp_and_git_protocols() {
        let diag = LspDiagnostic {
            range: LspRange {
                start: LspPosition { line: 10, character: 4 },
                end: LspPosition { line: 10, character: 12 },
            },
            severity: Some(DiagnosticSeverity::Error),
            message: "mismatched types".to_string(),
            source: Some("rust-analyzer".to_string()),
            code: None,
        };

        let json = serde_json::to_string(&diag).unwrap();
        let decoded: LspDiagnostic = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.message, "mismatched types");

        let entry = GitStatusEntry {
            path: std::path::PathBuf::from("src/main.rs"),
            status: GitStatusKind::Modified,
            is_staged: true,
        };
        assert!(entry.is_staged);

        // Test VS Code API 0-indexed severity and string severity deserialization
        let vscode_sev_json = r#"{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"severity":0,"message":"err"}"#;
        let d0: LspDiagnostic = serde_json::from_str(vscode_sev_json).unwrap();
        assert_eq!(d0.severity, Some(DiagnosticSeverity::Error));

        let str_sev_json = r#"{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"severity":"warning","message":"warn"}"#;
        let d_str: LspDiagnostic = serde_json::from_str(str_sev_json).unwrap();
        assert_eq!(d_str.severity, Some(DiagnosticSeverity::Warning));
    }
}
