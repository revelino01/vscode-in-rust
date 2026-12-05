#![forbid(unsafe_code)]
//! Pattern-based Terminal Quick Fixes suggested on failed shell commands.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuickFixKind {
    GitSetUpstream,
    GitSimilarCommand,
    FreePort,
    NpmInstall,
    NpmSimilarScript,
    CargoSimilarCommand,
    CargoAddCrate,
    RustupComponent,
    CommandNotFound,
    RetryElevated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalQuickFix {
    pub id: String,
    pub title: String,
    pub command: String,
    pub kind: QuickFixKind,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default = "default_true")]
    pub add_newline: bool,
}

fn default_true() -> bool {
    true
}

/// Strip basic ANSI CSI escape sequences so quick-fix pattern matching works cleanly on colored PTY output.
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'[' => {
                    i += 2;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                    continue;
                }
                b']' => {
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                _ => {
                    let step = input
                        .get(i + 1..)
                        .and_then(|s| s.chars().next())
                        .map_or(1, char::len_utf8);
                    i += 1 + step;
                    continue;
                }
            }
        }
        if let Some(ch) = input.get(i..).and_then(|s| s.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_safe_git_ref(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
}

fn is_safe_npm_segment(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_safe_npm_pkg(s: &str) -> bool {
    if let Some(rest) = s.strip_prefix('@') {
        match rest.split_once('/') {
            Some((scope, name)) => is_safe_npm_segment(scope) && is_safe_npm_segment(name),
            None => false,
        }
    } else {
        is_safe_npm_segment(s)
    }
}

fn is_safe_npm_script(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

fn is_safe_subcmd(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn contains_shell_metachars(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c,
            ';' | '&' | '|' | '$' | '`' | '>' | '<' | '(' | ')' | '{' | '}' | '\n' | '\r' | '\0'
        )
    })
}

/// Detect actionable terminal quick fixes for a completed command.
/// Returns an empty list for successful commands (`exit_code == Some(0)`).
pub fn detect_quick_fixes(
    command_line: &str,
    output: &str,
    exit_code: Option<i32>,
) -> Vec<TerminalQuickFix> {
    if exit_code == Some(0) {
        return Vec::new();
    }
    let clean = strip_ansi(output);
    let mut fixes: Vec<TerminalQuickFix> = Vec::new();
    let mut seen_cmds: Vec<String> = Vec::new();

    let mut push_unique = |fix: TerminalQuickFix| {
        if !seen_cmds.iter().any(|c| c == &fix.command) {
            seen_cmds.push(fix.command.clone());
            fixes.push(fix);
        }
    };

    // 1. git push --set-upstream origin <branch>
    if let Some(idx) = clean.find("git push --set-upstream ") {
        let rest = &clean[idx..];
        let suggested = rest
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches(['`', '\'', '"']);
        let tokens: Vec<&str> = suggested.split_whitespace().collect();
        if tokens.len() == 5
            && tokens[0] == "git"
            && tokens[1] == "push"
            && tokens[2] == "--set-upstream"
            && is_safe_git_ref(tokens[3])
            && is_safe_git_ref(tokens[4])
        {
            let cmd = format!("git push --set-upstream {} {}", tokens[3], tokens[4]);
            push_unique(TerminalQuickFix {
                id: "git.setUpstream".to_string(),
                title: format!("Run: {cmd}"),
                command: cmd,
                kind: QuickFixKind::GitSetUpstream,
                detail: Some("Set remote upstream tracking branch and push".to_string()),
                add_newline: true,
            });
        }
    } else if let Some(idx) = clean.find("The current branch ") {
        let rest = &clean[idx + "The current branch ".len()..];
        if let Some((branch, _)) = rest.split_once(" has no upstream branch") {
            let branch = branch.trim();
            if is_safe_git_ref(branch) {
                let cmd = format!("git push --set-upstream origin {branch}");
                push_unique(TerminalQuickFix {
                    id: "git.setUpstream".to_string(),
                    title: format!("Run: {cmd}"),
                    command: cmd,
                    kind: QuickFixKind::GitSetUpstream,
                    detail: Some("Set remote upstream tracking branch and push".to_string()),
                    add_newline: true,
                });
            }
        }
    }

    // 2. git similar command typo
    if clean.contains("is not a git command") {
        let bad_cmd = extract_between(&clean, "git: '", "' is not a git command");
        let mut collect = false;
        let mut found_git_similar = false;
        for line in clean.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("The most similar command") {
                collect = true;
                continue;
            }
            if collect {
                if trimmed.is_empty() {
                    if found_git_similar {
                        break;
                    }
                    continue;
                }
                if !trimmed.starts_with('-')
                    && trimmed
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-')
                {
                    let suggestion = if let Some(bad) = bad_cmd {
                        if !bad.is_empty() && !contains_shell_metachars(command_line) {
                            let replaced = command_line.replacen(bad, trimmed, 1);
                            if replaced == command_line {
                                format!("git {trimmed}")
                            } else {
                                replaced
                            }
                        } else {
                            format!("git {trimmed}")
                        }
                    } else {
                        format!("git {trimmed}")
                    };
                    push_unique(TerminalQuickFix {
                        id: format!("git.similar.{trimmed}"),
                        title: format!("Run: {suggestion}"),
                        command: suggestion,
                        kind: QuickFixKind::GitSimilarCommand,
                        detail: Some("Fix mistyped git subcommand".to_string()),
                        add_newline: true,
                    });
                    found_git_similar = true;
                } else {
                    break;
                }
            }
        }
    }

    // 3. Port already in use (EADDRINUSE / address already in use)
    let lower = clean.to_ascii_lowercase();
    if lower.contains("eaddrinuse") || lower.contains("address already in use") {
        if let Some(port) = extract_port(&clean) {
            #[cfg(windows)]
            let cmd = format!(
                "Get-NetTCPConnection -LocalPort {port} -ErrorAction SilentlyContinue | ForEach-Object {{ Stop-Process -Id $_.OwningProcess -Force }}"
            );
            #[cfg(not(windows))]
            let cmd = format!("lsof -ti :{port} | xargs kill -9");
            push_unique(TerminalQuickFix {
                id: format!("port.free.{port}"),
                title: format!("Free port {port}"),
                command: cmd,
                kind: QuickFixKind::FreePort,
                detail: Some(format!("Terminate the process listening on port {port}")),
                add_newline: true,
            });
        }
    }

    // 4. Missing npm/node module
    if let Some(module) = extract_between(&clean, "Cannot find module '", "'") {
        if !module.starts_with('.') && !module.starts_with('/') && !module.contains('\\') {
            let pkg = normalize_npm_package_name(module);
            if is_safe_npm_pkg(&pkg) {
                let cmd = format!("npm install {pkg}");
                push_unique(TerminalQuickFix {
                    id: format!("npm.install.{pkg}"),
                    title: format!("Install npm package '{pkg}'"),
                    command: cmd,
                    kind: QuickFixKind::NpmInstall,
                    detail: Some("Add missing Node.js dependency".to_string()),
                    add_newline: true,
                });
            }
        }
    }

    // 5. Missing npm script with "Did you mean this?"
    if clean.contains("Missing script:") {
        let mut saw_hint = false;
        for line in clean.lines() {
            let trimmed = line.trim();
            if trimmed.contains("Did you mean") {
                saw_hint = true;
                continue;
            }
            if saw_hint {
                if let Some(rest) = trimmed.strip_prefix("npm run ") {
                    let tokens: Vec<&str> = rest.split_whitespace().collect();
                    if tokens.len() == 1 && is_safe_npm_script(tokens[0]) {
                        let script = tokens[0];
                        let cmd = format!("npm run {script}");
                        push_unique(TerminalQuickFix {
                            id: format!("npm.script.{script}"),
                            title: format!("Run: {cmd}"),
                            command: cmd,
                            kind: QuickFixKind::NpmSimilarScript,
                            detail: Some("Run similar npm script".to_string()),
                            add_newline: true,
                        });
                    }
                }
            }
        }
    }

    // 6. Cargo unknown subcommand / rustup components
    if let Some(bad) = extract_between(&clean, "no such command: `", "`")
        .or_else(|| extract_between(&clean, "no such subcommand: `", "`"))
    {
        if let Some(good) = extract_between(&clean, "Did you mean `", "`")
            .or_else(|| extract_between(&clean, "a command with a similar name exists: `", "`"))
        {
            if is_safe_subcmd(good) {
                let cmd = if !bad.is_empty()
                    && command_line.contains(bad)
                    && !contains_shell_metachars(command_line)
                {
                    command_line.replacen(bad, good, 1)
                } else {
                    format!("cargo {good}")
                };
                push_unique(TerminalQuickFix {
                    id: format!("cargo.similar.{good}"),
                    title: format!("Run: {cmd}"),
                    command: cmd,
                    kind: QuickFixKind::CargoSimilarCommand,
                    detail: Some("Fix mistyped cargo subcommand".to_string()),
                    add_newline: true,
                });
            }
        } else if matches!(bad, "clippy" | "fmt") {
            let comp = if bad == "fmt" { "rustfmt" } else { "clippy" };
            push_unique(TerminalQuickFix {
                id: format!("rustup.component.{comp}"),
                title: format!("Install rustup component '{comp}'"),
                command: format!("rustup component add {comp}"),
                kind: QuickFixKind::RustupComponent,
                detail: Some(format!("Required for `cargo {bad}`")),
                add_newline: true,
            });
        }
    }

    // 7. Missing Rust crate in E0433 (`use of unresolved module or unlinked crate `foo``)
    if let Some(crate_name) =
        extract_between(&clean, "failed to resolve: use of undeclared crate or module `", "`")
            .or_else(|| extract_between(&clean, "use of unresolved module or unlinked crate `", "`"))
    {
        if is_safe_subcmd(crate_name)
            && !matches!(crate_name, "crate" | "super" | "self" | "std" | "core" | "alloc")
        {
            push_unique(TerminalQuickFix {
                id: format!("cargo.add.{crate_name}"),
                title: format!("Add crate '{crate_name}' with cargo add"),
                command: format!("cargo add {crate_name}"),
                kind: QuickFixKind::CargoAddCrate,
                detail: Some("Install unresolved crate dependency".to_string()),
                add_newline: true,
            });
        }
    }

    // 8. Generic "Permission denied" on non-Windows shells
    #[cfg(not(windows))]
    if (lower.contains("permission denied") || lower.contains("eacces"))
        && !command_line.trim().is_empty()
        && !command_line.trim_start().starts_with("sudo ")
        && !contains_shell_metachars(command_line)
    {
        let cmd = format!("sudo {}", command_line.trim());
        push_unique(TerminalQuickFix {
            id: "shell.sudo".to_string(),
            title: format!("Retry with sudo: {cmd}"),
            command: cmd,
            kind: QuickFixKind::RetryElevated,
            detail: Some("Re-run command with elevated permissions".to_string()),
            add_newline: true,
        });
    }

    // 9. Generic shell command typo hint (`Command 'foo' not found, did you mean:`)
    if let Some(hint) = extract_between(&clean, "command '", "' from deb") {
        if is_safe_subcmd(hint) {
            push_unique(TerminalQuickFix {
                id: format!("shell.similar.{hint}"),
                title: format!("Run: {hint}"),
                command: hint.to_string(),
                kind: QuickFixKind::CommandNotFound,
                detail: Some("Run suggested command".to_string()),
                add_newline: true,
            });
        }
    }

    fixes
}

fn extract_between<'a>(text: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    let start = text.find(prefix)? + prefix.len();
    let rest = &text[start..];
    let end = rest.find(suffix)?;
    Some(rest[..end].trim())
}

fn normalize_npm_package_name(spec: &str) -> String {
    if spec.starts_with('@') {
        let mut parts = spec.splitn(3, '/');
        match (parts.next(), parts.next()) {
            (Some(scope), Some(name)) if !name.is_empty() => format!("{scope}/{name}"),
            _ => String::new(),
        }
    } else {
        spec.split('/').next().unwrap_or("").to_string()
    }
}

fn extract_port(text: &str) -> Option<u16> {
    let bytes = text.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b':' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if let Ok(port_str) = std::str::from_utf8(&bytes[i + 1..j]) {
                if let Ok(port) = port_str.parse::<u16>() {
                    if port >= 80 {
                        return Some(port);
                    }
                }
            }
        }
    }
    let lower = text.to_ascii_lowercase();
    if let Some(idx) = lower.find("port ") {
        let rest = &text[idx + 5..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(port) = digits.parse::<u16>() {
            if port >= 1 {
                return Some(port);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_quick_fixes_git_upstream_and_typos() {
        let upstream_out = "fatal: The current branch feat/term has no upstream branch.\n\
To push the current branch and set the remote as upstream, use\n\n\
    git push --set-upstream origin feat/term\n";
        let fixes = detect_quick_fixes("git push", upstream_out, Some(128));
        assert_eq!(fixes.len(), 1);
        assert_eq!(fixes[0].kind, QuickFixKind::GitSetUpstream);
        assert_eq!(fixes[0].command, "git push --set-upstream origin feat/term");

        let typo_out = "git: 'stauts' is not a git command. See 'git --help'.\n\n\
The most similar command is\n\tstatus\n";
        let fixes2 = detect_quick_fixes("git stauts -s", typo_out, Some(1));
        assert_eq!(fixes2.len(), 1);
        assert_eq!(fixes2[0].kind, QuickFixKind::GitSimilarCommand);
        assert_eq!(fixes2[0].command, "git status -s");

        // Exit code 0 emits no quick fixes
        assert!(detect_quick_fixes("git push", upstream_out, Some(0)).is_empty());
    }

    #[test]
    fn test_quick_fixes_port_npm_and_cargo() {
        let port_out = "Error: listen EADDRINUSE: address already in use 127.0.0.1:3000";
        let port_fixes = detect_quick_fixes("npm start", port_out, Some(1));
        assert!(port_fixes.iter().any(|f| f.kind == QuickFixKind::FreePort && f.title.contains("3000")));

        let npm_out = "\x1b[31mError: Cannot find module '@scope/pkg/sub'\x1b[0m";
        let npm_fixes = detect_quick_fixes("node index.js", npm_out, Some(1));
        assert!(npm_fixes.iter().any(|f| f.command == "npm install @scope/pkg"));

        let cargo_out = "error: no such command: `tset`\n\n\tDid you mean `test`?\n";
        let cargo_fixes = detect_quick_fixes("cargo tset -p foo", cargo_out, Some(101));
        assert!(cargo_fixes.iter().any(|f| f.command == "cargo test -p foo"));

        let crate_out = "error[E0433]: failed to resolve: use of undeclared crate or module `serde_yaml`";
        let crate_fixes = detect_quick_fixes("cargo check", crate_out, Some(101));
        assert!(crate_fixes.iter().any(|f| f.command == "cargo add serde_yaml"));
    }

    #[test]
    fn test_quick_fix_strip_ansi_multibyte_and_rejects_shell_injection() {
        // ESC followed by multi-byte UTF-8 must not panic on continuation byte boundary.
        let cleaned = strip_ansi("\x1béok\x1b🦀end");
        assert_eq!(cleaned, "okend");

        // Shell metacharacters / extra tokens must be rejected in every quick-fix extractor.
        assert!(detect_quick_fixes(
            "git push",
            "git push --set-upstream origin main; rm -rf /\n",
            Some(128)
        )
        .is_empty());
        assert!(detect_quick_fixes(
            "git push",
            "The current branch main;id has no upstream branch",
            Some(128)
        )
        .is_empty());
        assert!(detect_quick_fixes(
            "node index.js",
            "Error: Cannot find module 'foo;id'",
            Some(1)
        )
        .is_empty());
        assert!(detect_quick_fixes(
            "npm run bld",
            "npm ERR! Missing script: \"bld\"\nDid you mean this?\n  npm run build;id\n",
            Some(1)
        )
        .is_empty());
        assert!(detect_quick_fixes(
            "cargo tset",
            "error: no such command: `tset`\nDid you mean `test;id`?\n",
            Some(101)
        )
        .is_empty());

        // Safe npm script with colon is accepted.
        let ok_script = detect_quick_fixes(
            "npm run bld",
            "npm ERR! Missing script: \"bld\"\nDid you mean this?\n  npm run build:prod\n",
            Some(1),
        );
        assert_eq!(ok_script.len(), 1);
        assert_eq!(ok_script[0].command, "npm run build:prod");
    }
}
