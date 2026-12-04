//! Codicon names and code points (`@vscode/codicons`, CC-BY-4.0, see
//! `resources/fonts/LICENSE-codicons.txt`) and `$(name)` label parsing.
//!
//! The table is generated from the package's `codicon.csv` and `codiconsLibrary.ts`.

use crate::theme::ProductIconTheme;
use std::sync::{Arc, OnceLock, RwLock};

/// Font family name declared by `codicon.ttf`.
pub const CODICON_FONT_FAMILY: &str = "codicon";

/// The bundled Codicon TrueType font.
pub const CODICON_FONT_BYTES: &[u8] = include_bytes!("../../../../resources/fonts/codicon.ttf");

/// Font family name declared by `seti.ttf`.
pub const SETI_FONT_FAMILY: &str = "seti";

/// The bundled Seti file-icon TrueType font.
pub const SETI_FONT_BYTES: &[u8] = include_bytes!("../../../../resources/fonts/seti.ttf");

/// `(name, glyph)` pairs sorted by name.
pub const CODICONS: &[(&str, char)] = &[
    ("account", '\u{eb99}'),
    ("activate-breakpoints", '\u{ea97}'),
    ("add", '\u{ea60}'),
    ("add-compact", '\u{ec9f}'),
    ("add-small", '\u{ec7b}'),
    ("agent", '\u{ec67}'),
    ("agent-compact", '\u{ecc0}'),
    ("alert", '\u{ea6c}'),
    ("archive", '\u{ea98}'),
    ("array", '\u{ea8a}'),
    ("arrow-both", '\u{ea99}'),
    ("arrow-circle-down", '\u{ebfc}'),
    ("arrow-circle-left", '\u{ebfd}'),
    ("arrow-circle-right", '\u{ebfe}'),
    ("arrow-circle-up", '\u{ebff}'),
    ("arrow-down", '\u{ea9a}'),
    ("arrow-left", '\u{ea9b}'),
    ("arrow-right", '\u{ea9c}'),
    ("arrow-small-down", '\u{ea9d}'),
    ("arrow-small-left", '\u{ea9e}'),
    ("arrow-small-right", '\u{ea9f}'),
    ("arrow-small-up", '\u{eaa0}'),
    ("arrow-swap", '\u{ebcb}'),
    ("arrow-up", '\u{eaa1}'),
    ("ask", '\u{ec80}'),
    ("ask-compact", '\u{ecc1}'),
    ("attach", '\u{ec34}'),
    ("attach-compact", '\u{eca0}'),
    ("azure", '\u{ebd8}'),
    ("azure-devops", '\u{ebe8}'),
    ("beaker", '\u{ea79}'),
    ("beaker-compact", '\u{eca1}'),
    ("beaker-stop", '\u{ebe1}'),
    ("bell", '\u{eaa2}'),
    ("bell-dot", '\u{eb9a}'),
    ("bell-slash", '\u{ec08}'),
    ("bell-slash-dot", '\u{ec09}'),
    ("blank", '\u{ec03}'),
    ("bold", '\u{eaa3}'),
    ("book", '\u{eaa4}'),
    ("bookmark", '\u{eaa5}'),
    ("bracket", '\u{eb0f}'),
    ("bracket-dot", '\u{ebe5}'),
    ("bracket-error", '\u{ebe6}'),
    ("briefcase", '\u{eaac}'),
    ("broadcast", '\u{eaad}'),
    ("browser", '\u{eaae}'),
    ("bug", '\u{eaaf}'),
    ("build", '\u{ec5a}'),
    ("calendar", '\u{eab0}'),
    ("call-incoming", '\u{eb92}'),
    ("call-outgoing", '\u{eb93}'),
    ("case-sensitive", '\u{eab1}'),
    ("chat-export", '\u{ec87}'),
    ("chat-import", '\u{ec86}'),
    ("chat-sparkle", '\u{ec4f}'),
    ("chat-sparkle-error", '\u{ec56}'),
    ("chat-sparkle-warning", '\u{ec55}'),
    ("check", '\u{eab2}'),
    ("check-all", '\u{ebb1}'),
    ("check-compact", '\u{eca2}'),
    ("checklist", '\u{eab3}'),
    ("checklist-compact", '\u{eca3}'),
    ("chevron-down", '\u{eab4}'),
    ("chevron-down-compact", '\u{eca4}'),
    ("chevron-left", '\u{eab5}'),
    ("chevron-left-compact", '\u{eca5}'),
    ("chevron-right", '\u{eab6}'),
    ("chevron-right-compact", '\u{eca6}'),
    ("chevron-up", '\u{eab7}'),
    ("chevron-up-compact", '\u{eca7}'),
    ("chip", '\u{ec19}'),
    ("chrome-close", '\u{eab8}'),
    ("chrome-maximize", '\u{eab9}'),
    ("chrome-minimize", '\u{eaba}'),
    ("chrome-restore", '\u{eabb}'),
    ("circle", '\u{eabc}'),
    ("circle-filled", '\u{ea71}'),
    ("circle-filled-compact", '\u{eca8}'),
    ("circle-large", '\u{ebb5}'),
    ("circle-large-filled", '\u{ebb4}'),
    ("circle-large-outline", '\u{ebb5}'),
    ("circle-outline", '\u{eabc}'),
    ("circle-slash", '\u{eabd}'),
    ("circle-slash-compact", '\u{ec89}'),
    ("circle-small", '\u{ec07}'),
    ("circle-small-filled", '\u{eb8a}'),
    ("circle-small-filled-compact", '\u{eca9}'),
    ("circuit-board", '\u{eabe}'),
    ("claude", '\u{ec82}'),
    ("clear-all", '\u{eabf}'),
    ("clippy", '\u{eac0}'),
    ("clock", '\u{ea82}'),
    ("clockface", '\u{ec75}'),
    ("clone", '\u{ea78}'),
    ("close", '\u{ea76}'),
    ("close-all", '\u{eac1}'),
    ("close-compact", '\u{ecaa}'),
    ("close-dirty", '\u{ea71}'),
    ("cloud", '\u{ebaa}'),
    ("cloud-compact", '\u{ecbf}'),
    ("cloud-download", '\u{eac2}'),
    ("cloud-small", '\u{ec7a}'),
    ("cloud-upload", '\u{eac3}'),
    ("code", '\u{eac4}'),
    ("code-oss", '\u{ec2b}'),
    ("code-review", '\u{ec37}'),
    ("coffee", '\u{ec15}'),
    ("collapse-all", '\u{eac5}'),
    ("collapse-all-compact", '\u{ecab}'),
    ("collection", '\u{ec57}'),
    ("collection-small", '\u{ec78}'),
    ("color-mode", '\u{eac6}'),
    ("combine", '\u{ebb6}'),
    ("comment", '\u{ea6b}'),
    ("comment-add", '\u{ea6b}'),
    ("comment-compact", '\u{ecac}'),
    ("comment-discussion", '\u{eac7}'),
    ("comment-discussion-quote", '\u{ec5b}'),
    ("comment-discussion-sparkle", '\u{ec54}'),
    ("comment-draft", '\u{ec0e}'),
    ("comment-unresolved", '\u{ec0a}'),
    ("comment-unresolved-compact", '\u{ecad}'),
    ("compare-changes", '\u{eafd}'),
    ("compass", '\u{ebd5}'),
    ("compass-active", '\u{ebd7}'),
    ("compass-dot", '\u{ebd6}'),
    ("console", '\u{ea85}'),
    ("copilot", '\u{ec1e}'),
    ("copilot-blocked", '\u{ec3d}'),
    ("copilot-compact", '\u{ec8a}'),
    ("copilot-error", '\u{ec4d}'),
    ("copilot-in-progress", '\u{ec4c}'),
    ("copilot-large", '\u{ec3a}'),
    ("copilot-not-connected", '\u{ec3e}'),
    ("copilot-snooze", '\u{ec52}'),
    ("copilot-success", '\u{ec4e}'),
    ("copilot-unavailable", '\u{ec42}'),
    ("copilot-warning", '\u{ec38}'),
    ("copilot-warning-large", '\u{ec3b}'),
    ("copy", '\u{ebcc}'),
    ("coverage", '\u{ec2e}'),
    ("credit-card", '\u{eac9}'),
    ("cursor", '\u{ec5c}'),
    ("dash", '\u{eacc}'),
    ("dashboard", '\u{eacd}'),
    ("database", '\u{eace}'),
    ("debug", '\u{ead8}'),
    ("debug-all", '\u{ebdc}'),
    ("debug-alt", '\u{eb91}'),
    ("debug-alt-small", '\u{eba8}'),
    ("debug-breakpoint", '\u{ea71}'),
    ("debug-breakpoint-conditional", '\u{eaa7}'),
    ("debug-breakpoint-conditional-disabled", '\u{eaa7}'),
    ("debug-breakpoint-conditional-unverified", '\u{eaa6}'),
    ("debug-breakpoint-data", '\u{eaa9}'),
    ("debug-breakpoint-data-disabled", '\u{eaa9}'),
    ("debug-breakpoint-data-unverified", '\u{eaa8}'),
    ("debug-breakpoint-disabled", '\u{ea71}'),
    ("debug-breakpoint-function", '\u{eb88}'),
    ("debug-breakpoint-function-disabled", '\u{eb88}'),
    ("debug-breakpoint-function-unverified", '\u{eb87}'),
    ("debug-breakpoint-log", '\u{eaab}'),
    ("debug-breakpoint-log-disabled", '\u{eaab}'),
    ("debug-breakpoint-log-unverified", '\u{eaaa}'),
    ("debug-breakpoint-unsupported", '\u{eb8c}'),
    ("debug-breakpoint-unverified", '\u{eabc}'),
    ("debug-connected", '\u{ec63}'),
    ("debug-connected-compact", '\u{ecae}'),
    ("debug-console", '\u{eb9b}'),
    ("debug-continue", '\u{eacf}'),
    ("debug-continue-small", '\u{ebe0}'),
    ("debug-coverage", '\u{ebdd}'),
    ("debug-disconnect", '\u{ead0}'),
    ("debug-disconnect-compact", '\u{ecaf}'),
    ("debug-hint", '\u{ea71}'),
    ("debug-line-by-line", '\u{ebd0}'),
    ("debug-pause", '\u{ead1}'),
    ("debug-rerun", '\u{ebc0}'),
    ("debug-restart", '\u{ead2}'),
    ("debug-restart-frame", '\u{eb90}'),
    ("debug-reverse-continue", '\u{eb8e}'),
    ("debug-stackframe", '\u{eb8b}'),
    ("debug-stackframe-active", '\u{eb89}'),
    ("debug-stackframe-dot", '\u{eb8a}'),
    ("debug-stackframe-focused", '\u{eb8b}'),
    ("debug-start", '\u{ead3}'),
    ("debug-step-back", '\u{eb8f}'),
    ("debug-step-into", '\u{ead4}'),
    ("debug-step-out", '\u{ead5}'),
    ("debug-step-over", '\u{ead6}'),
    ("debug-stop", '\u{ead7}'),
    ("desktop-download", '\u{ea78}'),
    ("developer-tools", '\u{ecbe}'),
    ("device-camera", '\u{eada}'),
    ("device-camera-video", '\u{ead9}'),
    ("device-desktop", '\u{ea7a}'),
    ("device-mobile", '\u{eadb}'),
    ("diff", '\u{eae1}'),
    ("diff-added", '\u{eadc}'),
    ("diff-ignored", '\u{eadd}'),
    ("diff-modified", '\u{eade}'),
    ("diff-multiple", '\u{ec23}'),
    ("diff-removed", '\u{eadf}'),
    ("diff-renamed", '\u{eae0}'),
    ("diff-sidebyside", '\u{eae1}'),
    ("diff-single", '\u{ec22}'),
    ("discard", '\u{eae2}'),
    ("download", '\u{ec74}'),
    ("edit", '\u{ea73}'),
    ("edit-code", '\u{ec68}'),
    ("edit-compact", '\u{ecb0}'),
    ("edit-session", '\u{ec36}'),
    ("edit-sparkle", '\u{ec51}'),
    ("editor-layout", '\u{eae3}'),
    ("ellipsis", '\u{ea7c}'),
    ("empty-window", '\u{eae4}'),
    ("eraser", '\u{ec5d}'),
    ("error", '\u{ea87}'),
    ("error-compact", '\u{ec98}'),
    ("error-small", '\u{ebfb}'),
    ("exclude", '\u{eae5}'),
    ("expand-all", '\u{eb95}'),
    ("export", '\u{ebac}'),
    ("extensions", '\u{eae6}'),
    ("extensions-large", '\u{ec48}'),
    ("eye", '\u{ea70}'),
    ("eye-closed", '\u{eae7}'),
    ("eye-unwatch", '\u{ea70}'),
    ("eye-watch", '\u{ea70}'),
    ("feedback", '\u{eb96}'),
    ("file", '\u{ea7b}'),
    ("file-add", '\u{ea7f}'),
    ("file-binary", '\u{eae8}'),
    ("file-code", '\u{eae9}'),
    ("file-directory", '\u{ea83}'),
    ("file-directory-create", '\u{ea80}'),
    ("file-media", '\u{eaea}'),
    ("file-media-compact", '\u{ecb1}'),
    ("file-pdf", '\u{eaeb}'),
    ("file-submodule", '\u{eaec}'),
    ("file-symlink-directory", '\u{eaed}'),
    ("file-symlink-file", '\u{eaee}'),
    ("file-text", '\u{ec5e}'),
    ("file-zip", '\u{eaef}'),
    ("files", '\u{eaf0}'),
    ("filter", '\u{eaf1}'),
    ("filter-filled", '\u{ebce}'),
    ("fish1-happy", '\u{ecd4}'),
    ("fish1-neutral", '\u{ecd5}'),
    ("fish1-sad", '\u{ecd6}'),
    ("fish1-very-sad", '\u{ecd7}'),
    ("fish2-happy", '\u{ecd8}'),
    ("fish2-neutral", '\u{ecd9}'),
    ("fish2-sad", '\u{ecda}'),
    ("fish2-very-sad", '\u{ecdb}'),
    ("fish3-happy", '\u{ecdc}'),
    ("fish3-neutral", '\u{ecdd}'),
    ("fish3-sad", '\u{ecde}'),
    ("fish3-very-sad", '\u{ecdf}'),
    ("fish4-happy", '\u{ece0}'),
    ("fish4-neutral", '\u{ece1}'),
    ("fish4-sad", '\u{ece2}'),
    ("fish4-very-sad", '\u{ece3}'),
    ("flag", '\u{ec3f}'),
    ("flame", '\u{eaf2}'),
    ("fold", '\u{eaf5}'),
    ("fold-down", '\u{eaf3}'),
    ("fold-horizontal", '\u{ec05}'),
    ("fold-horizontal-filled", '\u{ec06}'),
    ("fold-up", '\u{eaf4}'),
    ("fold-vertical", '\u{ec30}'),
    ("fold-vertical-filled", '\u{ec31}'),
    ("folder", '\u{ea83}'),
    ("folder-active", '\u{eaf6}'),
    ("folder-compact", '\u{ec8c}'),
    ("folder-library", '\u{ebdf}'),
    ("folder-opened", '\u{eaf7}'),
    ("folder-opened-compact", '\u{ec8b}'),
    ("forward", '\u{ec73}'),
    ("game", '\u{ec17}'),
    ("gather", '\u{ebb6}'),
    ("gear", '\u{eaf8}'),
    ("gear-compact", '\u{ec8d}'),
    ("gift", '\u{eaf9}'),
    ("gist", '\u{eafb}'),
    ("gist-fork", '\u{ea63}'),
    ("gist-new", '\u{ea60}'),
    ("gist-private", '\u{ea75}'),
    ("gist-secret", '\u{eafa}'),
    ("git-branch", '\u{ec6f}'),
    ("git-branch-changes", '\u{ec6c}'),
    ("git-branch-compact", '\u{ec8e}'),
    ("git-branch-conflicts", '\u{ec6e}'),
    ("git-branch-create", '\u{ec6f}'),
    ("git-branch-delete", '\u{ec6f}'),
    ("git-branch-staged-changes", '\u{ec6d}'),
    ("git-commit", '\u{eafc}'),
    ("git-compare", '\u{eafd}'),
    ("git-fetch", '\u{ecb2}'),
    ("git-fork-private", '\u{ea75}'),
    ("git-merge", '\u{eafe}'),
    ("git-pull-request", '\u{ea64}'),
    ("git-pull-request-abandoned", '\u{ea64}'),
    ("git-pull-request-assignee", '\u{eb99}'),
    ("git-pull-request-closed", '\u{ebda}'),
    ("git-pull-request-comment", '\u{ecc5}'),
    ("git-pull-request-create", '\u{ebbc}'),
    ("git-pull-request-done", '\u{ec46}'),
    ("git-pull-request-draft", '\u{ebdb}'),
    ("git-pull-request-error", '\u{ecc6}'),
    ("git-pull-request-go-to-changes", '\u{ec0b}'),
    ("git-pull-request-label", '\u{ea66}'),
    ("git-pull-request-milestone", '\u{eb20}'),
    ("git-pull-request-new-changes", '\u{ec0c}'),
    ("git-pull-request-reviewer", '\u{eb96}'),
    ("git-stash", '\u{ec26}'),
    ("git-stash-apply", '\u{ec27}'),
    ("git-stash-pop", '\u{ec28}'),
    ("github", '\u{ea84}'),
    ("github-action", '\u{eaff}'),
    ("github-alt", '\u{eb00}'),
    ("github-inverted", '\u{eba1}'),
    ("github-project", '\u{ec2f}'),
    ("globe", '\u{eb01}'),
    ("go-to-editing-session", '\u{ec35}'),
    ("go-to-file", '\u{ea94}'),
    ("go-to-search", '\u{ec32}'),
    ("google-gemini", '\u{ecd1}'),
    ("grabber", '\u{eb02}'),
    ("graph", '\u{eb03}'),
    ("graph-left", '\u{ebad}'),
    ("graph-line", '\u{ebe2}'),
    ("graph-scatter", '\u{ebe3}'),
    ("gripper", '\u{eb04}'),
    ("group-by-ref-type", '\u{eb97}'),
    ("heart", '\u{eb05}'),
    ("heart-filled", '\u{ec04}'),
    ("history", '\u{ea82}'),
    ("home", '\u{eb06}'),
    ("horizontal-rule", '\u{eb07}'),
    ("hubot", '\u{eb08}'),
    ("important", '\u{ec9b}'),
    ("important-compact", '\u{ec9c}'),
    ("inbox", '\u{eb09}'),
    ("indent", '\u{ebf9}'),
    ("index-zero", '\u{ec66}'),
    ("info", '\u{ea74}'),
    ("insert", '\u{ec11}'),
    ("inspect", '\u{ebd1}'),
    ("issue-closed", '\u{eba4}'),
    ("issue-draft", '\u{ebd9}'),
    ("issue-opened", '\u{ea74}'),
    ("issue-reopened", '\u{eb0b}'),
    ("issues", '\u{eb0c}'),
    ("italic", '\u{eb0d}'),
    ("jersey", '\u{eb0e}'),
    ("json", '\u{eb0f}'),
    ("kebab-horizontal", '\u{ea7c}'),
    ("kebab-vertical", '\u{eb10}'),
    ("key", '\u{eb11}'),
    ("keyboard", '\u{ea65}'),
    ("keyboard-tab", '\u{ec3c}'),
    ("keyboard-tab-above", '\u{ec44}'),
    ("keyboard-tab-below", '\u{ec45}'),
    ("kimi", '\u{ecd2}'),
    ("law", '\u{eb12}'),
    ("layers", '\u{ebd2}'),
    ("layers-active", '\u{ebd4}'),
    ("layers-dot", '\u{ebd3}'),
    ("layout", '\u{ebeb}'),
    ("layout-activitybar-left", '\u{ebec}'),
    ("layout-activitybar-right", '\u{ebed}'),
    ("layout-centered", '\u{ebf7}'),
    ("layout-menubar", '\u{ebf6}'),
    ("layout-panel", '\u{ebf2}'),
    ("layout-panel-center", '\u{ebef}'),
    ("layout-panel-dock", '\u{ec49}'),
    ("layout-panel-justify", '\u{ebf0}'),
    ("layout-panel-left", '\u{ebee}'),
    ("layout-panel-off", '\u{ec01}'),
    ("layout-panel-right", '\u{ebf1}'),
    ("layout-sidebar-left", '\u{ebf3}'),
    ("layout-sidebar-left-dock", '\u{ec4a}'),
    ("layout-sidebar-left-off", '\u{ec02}'),
    ("layout-sidebar-right", '\u{ebf4}'),
    ("layout-sidebar-right-dock", '\u{ec4b}'),
    ("layout-sidebar-right-off", '\u{ec00}'),
    ("layout-statusbar", '\u{ebf5}'),
    ("library", '\u{eb9c}'),
    ("library-compact", '\u{ec8f}'),
    ("light-bulb", '\u{ea61}'),
    ("lightbulb", '\u{ea61}'),
    ("lightbulb-autofix", '\u{eb13}'),
    ("lightbulb-compact", '\u{ecb3}'),
    ("lightbulb-empty", '\u{ec40}'),
    ("lightbulb-sparkle", '\u{ec1f}'),
    ("link", '\u{eb15}'),
    ("link-external", '\u{eb14}'),
    ("list-filter", '\u{eb83}'),
    ("list-flat", '\u{eb84}'),
    ("list-ordered", '\u{eb16}'),
    ("list-selection", '\u{eb85}'),
    ("list-tree", '\u{eb86}'),
    ("list-unordered", '\u{eb17}'),
    ("live-share", '\u{eb18}'),
    ("loading", '\u{eb19}'),
    ("loading-compact", '\u{ecb4}'),
    ("location", '\u{eb1a}'),
    ("lock", '\u{ea75}'),
    ("lock-small", '\u{ebe7}'),
    ("log-in", '\u{ea6f}'),
    ("log-out", '\u{ea6e}'),
    ("logo-github", '\u{ea84}'),
    ("magnet", '\u{ebae}'),
    ("mail", '\u{eb1c}'),
    ("mail-read", '\u{eb1b}'),
    ("mail-reply", '\u{ea7d}'),
    ("map", '\u{ec05}'),
    ("map-filled", '\u{ec06}'),
    ("map-horizontal", '\u{ec05}'),
    ("map-horizontal-filled", '\u{ec06}'),
    ("map-vertical", '\u{ec30}'),
    ("map-vertical-filled", '\u{ec31}'),
    ("mark-github", '\u{ea84}'),
    ("markdown", '\u{eb1d}'),
    ("mcp", '\u{ec47}'),
    ("megaphone", '\u{eb1e}'),
    ("mention", '\u{eb1f}'),
    ("menu", '\u{eb94}'),
    ("merge", '\u{ebab}'),
    ("merge-into", '\u{ec6b}'),
    ("mic", '\u{ec12}'),
    ("mic-download", '\u{eccd}'),
    ("mic-download-compact", '\u{ecce}'),
    ("mic-filled", '\u{ec1c}'),
    ("microscope", '\u{ea79}'),
    ("microsoft", '\u{ecd3}'),
    ("milestone", '\u{eb20}'),
    ("mirror", '\u{ea69}'),
    ("mirror-private", '\u{ea75}'),
    ("mirror-public", '\u{ea69}'),
    ("more", '\u{ea7c}'),
    ("mortar-board", '\u{eb21}'),
    ("move", '\u{eb22}'),
    ("multiple-windows", '\u{eb23}'),
    ("music", '\u{ec1b}'),
    ("mute", '\u{eb24}'),
    ("new-collection", '\u{ec58}'),
    ("new-file", '\u{ea7f}'),
    ("new-folder", '\u{ea80}'),
    ("new-session", '\u{ec84}'),
    ("newline", '\u{ebea}'),
    ("no-newline", '\u{eb25}'),
    ("note", '\u{eb26}'),
    ("notebook", '\u{ebaf}'),
    ("notebook-template", '\u{ebbf}'),
    ("octoface", '\u{eb27}'),
    ("open-in-product", '\u{ec65}'),
    ("open-in-window", '\u{ec83}'),
    ("open-preview", '\u{eb28}'),
    ("openai", '\u{ec81}'),
    ("organization", '\u{ea7e}'),
    ("organization-filled", '\u{ea7e}'),
    ("organization-outline", '\u{ea7e}'),
    ("output", '\u{eb9d}'),
    ("package", '\u{eb29}'),
    ("paintcan", '\u{eb2a}'),
    ("pass", '\u{eba4}'),
    ("pass-compact", '\u{ec9a}'),
    ("pass-filled", '\u{ebb3}'),
    ("pass-filled-compact", '\u{ecb5}'),
    ("pencil", '\u{ea73}'),
    ("percentage", '\u{ec33}'),
    ("person", '\u{ea67}'),
    ("person-add", '\u{ebcd}'),
    ("person-filled", '\u{ea67}'),
    ("person-follow", '\u{ea67}'),
    ("person-outline", '\u{ea67}'),
    ("person-voice", '\u{ece4}'),
    ("person-voice-compact", '\u{ece5}'),
    ("person-voice-filled", '\u{ece6}'),
    ("person-voice-filled-compact", '\u{ece7}'),
    ("piano", '\u{ec1a}'),
    ("pie-chart", '\u{ebe4}'),
    ("pin", '\u{eb2b}'),
    ("pinned", '\u{eba0}'),
    ("pinned-dirty", '\u{ebb2}'),
    ("play", '\u{eb2c}'),
    ("play-circle", '\u{eba6}'),
    ("plug", '\u{eb2d}'),
    ("plus", '\u{ea60}'),
    ("preserve-case", '\u{eb2e}'),
    ("preview", '\u{eb2f}'),
    ("primitive-dot", '\u{ea71}'),
    ("primitive-square", '\u{ea72}'),
    ("project", '\u{eb30}'),
    ("project-compact", '\u{ecb6}'),
    ("pulse", '\u{eb31}'),
    ("python", '\u{ec39}'),
    ("question", '\u{eb32}'),
    ("quote", '\u{eb33}'),
    ("quotes", '\u{ec60}'),
    ("radio-tower", '\u{eb34}'),
    ("reactions", '\u{eb35}'),
    ("record", '\u{eba7}'),
    ("record-keys", '\u{ea65}'),
    ("record-keys-compact", '\u{ec90}'),
    ("record-small", '\u{ebfa}'),
    ("redo", '\u{ebb0}'),
    ("references", '\u{eb36}'),
    ("refresh", '\u{eb37}'),
    ("refresh-compact", '\u{ecb7}'),
    ("regex", '\u{eb38}'),
    ("remote", '\u{eb3a}'),
    ("remote-compact", '\u{ec91}'),
    ("remote-explorer", '\u{eb39}'),
    ("remove", '\u{eb3b}'),
    ("remove-close", '\u{ea76}'),
    ("remove-small", '\u{ec7c}'),
    ("rename", '\u{ec61}'),
    ("repl", '\u{ea85}'),
    ("replace", '\u{eb3d}'),
    ("replace-all", '\u{eb3c}'),
    ("reply", '\u{ea7d}'),
    ("repo", '\u{ea62}'),
    ("repo-clone", '\u{eb3e}'),
    ("repo-compact", '\u{ec93}'),
    ("repo-create", '\u{ea60}'),
    ("repo-delete", '\u{ea62}'),
    ("repo-fetch", '\u{ec1d}'),
    ("repo-force-push", '\u{eb3f}'),
    ("repo-forked", '\u{ea63}'),
    ("repo-forked-compact", '\u{ec92}'),
    ("repo-pinned", '\u{ec43}'),
    ("repo-pull", '\u{eb40}'),
    ("repo-push", '\u{eb41}'),
    ("repo-selected", '\u{ec69}'),
    ("repo-sync", '\u{ea77}'),
    ("report", '\u{eb42}'),
    ("request-changes", '\u{eb43}'),
    ("right-panel-hide", '\u{ecc7}'),
    ("right-panel-show", '\u{ecc8}'),
    ("robot", '\u{ec20}'),
    ("rocket", '\u{eb44}'),
    ("rocket-compact", '\u{ec9d}'),
    ("root-folder", '\u{eb46}'),
    ("root-folder-opened", '\u{eb45}'),
    ("rss", '\u{eb47}'),
    ("ruby", '\u{eb48}'),
    ("run", '\u{eb2c}'),
    ("run-above", '\u{ebbd}'),
    ("run-all", '\u{eb9e}'),
    ("run-all-coverage", '\u{ec2d}'),
    ("run-below", '\u{ebbe}'),
    ("run-compact", '\u{ecc4}'),
    ("run-coverage", '\u{ec2c}'),
    ("run-errors", '\u{ebde}'),
    ("run-with-deps", '\u{ec62}'),
    ("save", '\u{eb4b}'),
    ("save-all", '\u{eb49}'),
    ("save-as", '\u{eb4a}'),
    ("screen-cut", '\u{ec7f}'),
    ("screen-full", '\u{eb4c}'),
    ("screen-normal", '\u{eb4d}'),
    ("search", '\u{ea6d}'),
    ("search-compact", '\u{ecb8}'),
    ("search-fuzzy", '\u{ec0d}'),
    ("search-large", '\u{ec70}'),
    ("search-save", '\u{ea6d}'),
    ("search-sparkle", '\u{ec50}'),
    ("search-stop", '\u{eb4e}'),
    ("selection", '\u{eb85}'),
    ("send", '\u{ec0f}'),
    ("send-to-remote-agent", '\u{ec53}'),
    ("server", '\u{eb50}'),
    ("server-environment", '\u{eba3}'),
    ("server-process", '\u{eba2}'),
    ("session-in-progress", '\u{ec77}'),
    ("session-in-progress-compact", '\u{ecb9}'),
    ("settings", '\u{eb52}'),
    ("settings-compact", '\u{ecc2}'),
    ("settings-gear", '\u{eb51}'),
    ("share", '\u{ec25}'),
    ("share-window", '\u{ec88}'),
    ("shield", '\u{eb53}'),
    ("shield-compact", '\u{ec94}'),
    ("sign-in", '\u{ea6f}'),
    ("sign-out", '\u{ea6e}'),
    ("skip", '\u{ec6a}'),
    ("smiley", '\u{eb54}'),
    ("snake", '\u{ec16}'),
    ("sort-percentage", '\u{ec33}'),
    ("sort-precedence", '\u{eb55}'),
    ("source-control", '\u{ea68}'),
    ("sparkle", '\u{ec10}'),
    ("sparkle-compact", '\u{ec95}'),
    ("sparkle-filled", '\u{ec21}'),
    ("split-horizontal", '\u{eb56}'),
    ("split-vertical", '\u{eb57}'),
    ("squirrel", '\u{eb58}'),
    ("star", '\u{ea6a}'),
    ("star-add", '\u{ea6a}'),
    ("star-delete", '\u{ea6a}'),
    ("star-empty", '\u{ea6a}'),
    ("star-full", '\u{eb59}'),
    ("star-half", '\u{eb5a}'),
    ("stop", '\u{ea87}'),
    ("stop-circle", '\u{eba5}'),
    ("strikethrough", '\u{ec64}'),
    ("surround-with", '\u{ec24}'),
    ("symbol-array", '\u{ea8a}'),
    ("symbol-boolean", '\u{ea8f}'),
    ("symbol-class", '\u{eb5b}'),
    ("symbol-color", '\u{eb5c}'),
    ("symbol-color-compact", '\u{ec96}'),
    ("symbol-constant", '\u{eb5d}'),
    ("symbol-constructor", '\u{ea8c}'),
    ("symbol-enum", '\u{ea95}'),
    ("symbol-enum-member", '\u{eb5e}'),
    ("symbol-event", '\u{ea86}'),
    ("symbol-field", '\u{eb5f}'),
    ("symbol-file", '\u{ea7b}'),
    ("symbol-folder", '\u{ea83}'),
    ("symbol-function", '\u{ea8c}'),
    ("symbol-interface", '\u{eb61}'),
    ("symbol-key", '\u{ea93}'),
    ("symbol-keyword", '\u{eb62}'),
    ("symbol-method", '\u{ea8c}'),
    ("symbol-method-arrow", '\u{ec41}'),
    ("symbol-misc", '\u{eb63}'),
    ("symbol-module", '\u{ea8b}'),
    ("symbol-namespace", '\u{ea8b}'),
    ("symbol-null", '\u{ea8f}'),
    ("symbol-number", '\u{ea90}'),
    ("symbol-numeric", '\u{ea90}'),
    ("symbol-object", '\u{ea8b}'),
    ("symbol-operator", '\u{eb64}'),
    ("symbol-package", '\u{ea8b}'),
    ("symbol-parameter", '\u{ea92}'),
    ("symbol-property", '\u{eb65}'),
    ("symbol-reference", '\u{ea94}'),
    ("symbol-ruler", '\u{ea96}'),
    ("symbol-snippet", '\u{eb66}'),
    ("symbol-string", '\u{ea93}'),
    ("symbol-struct", '\u{ea91}'),
    ("symbol-structure", '\u{ea91}'),
    ("symbol-text", '\u{ea93}'),
    ("symbol-type-parameter", '\u{ea92}'),
    ("symbol-unit", '\u{ea96}'),
    ("symbol-value", '\u{ea95}'),
    ("symbol-variable", '\u{ea88}'),
    ("sync", '\u{ea77}'),
    ("sync-compact", '\u{ecba}'),
    ("sync-ignored", '\u{eb9f}'),
    ("table", '\u{ebb7}'),
    ("tag", '\u{ea66}'),
    ("tag-add", '\u{ea66}'),
    ("tag-remove", '\u{ea66}'),
    ("target", '\u{ebf8}'),
    ("tasklist", '\u{eb67}'),
    ("telescope", '\u{eb68}'),
    ("terminal", '\u{ea85}'),
    ("terminal-bash", '\u{ebca}'),
    ("terminal-cmd", '\u{ebc4}'),
    ("terminal-compact", '\u{ecbb}'),
    ("terminal-debian", '\u{ebc5}'),
    ("terminal-decoration-error", '\u{ebfb}'),
    ("terminal-decoration-incomplete", '\u{eabc}'),
    ("terminal-decoration-mark", '\u{eb8a}'),
    ("terminal-decoration-success", '\u{ea71}'),
    ("terminal-git-bash", '\u{ec71}'),
    ("terminal-linux", '\u{ebc6}'),
    ("terminal-powershell", '\u{ebc7}'),
    ("terminal-secure", '\u{ec85}'),
    ("terminal-tmux", '\u{ebc8}'),
    ("terminal-ubuntu", '\u{ebc9}'),
    ("text-size", '\u{eb69}'),
    ("thinking", '\u{ec59}'),
    ("three-bars", '\u{eb6a}'),
    ("thumbsdown", '\u{eb6b}'),
    ("thumbsdown-filled", '\u{ec13}'),
    ("thumbsup", '\u{eb6c}'),
    ("thumbsup-filled", '\u{ec14}'),
    ("tools", '\u{eb6d}'),
    ("trash", '\u{ea81}'),
    ("trashcan", '\u{ea81}'),
    ("triangle-down", '\u{eb6e}'),
    ("triangle-left", '\u{eb6f}'),
    ("triangle-right", '\u{eb70}'),
    ("triangle-up", '\u{eb71}'),
    ("twitter", '\u{eb72}'),
    ("type-hierarchy", '\u{ebb9}'),
    ("type-hierarchy-sub", '\u{ebba}'),
    ("type-hierarchy-super", '\u{ebbb}'),
    ("unarchive", '\u{ec76}'),
    ("unfold", '\u{eb73}'),
    ("ungroup-by-ref-type", '\u{eb98}'),
    ("unlock", '\u{eb74}'),
    ("unmute", '\u{eb75}'),
    ("unpin", '\u{ec9e}'),
    ("unverified", '\u{eb76}'),
    ("variable", '\u{ea88}'),
    ("variable-group", '\u{ebb8}'),
    ("verified", '\u{eb77}'),
    ("verified-filled", '\u{ebe9}'),
    ("versions", '\u{eb23}'),
    ("vm", '\u{ea7a}'),
    ("vm-active", '\u{eb79}'),
    ("vm-compact", '\u{ecc3}'),
    ("vm-connect", '\u{eba9}'),
    ("vm-outline", '\u{eb7a}'),
    ("vm-pending", '\u{ecbc}'),
    ("vm-running", '\u{eb7b}'),
    ("vm-small", '\u{ec79}'),
    ("voice-mode", '\u{eccb}'),
    ("voice-mode-compact", '\u{eccc}'),
    ("voice-mode-download", '\u{eccf}'),
    ("voice-mode-download-compact", '\u{ecd0}'),
    ("vr", '\u{ec18}'),
    ("vscode", '\u{ec29}'),
    ("vscode-insiders", '\u{ec2a}'),
    ("vscode-insiders-outline", '\u{ecc9}'),
    ("vscode-outline", '\u{ecca}'),
    ("wand", '\u{ebcf}'),
    ("warning", '\u{ea6c}'),
    ("warning-compact", '\u{ec99}'),
    ("watch", '\u{eb7c}'),
    ("whitespace", '\u{eb7d}'),
    ("whole-word", '\u{eb7e}'),
    ("window", '\u{eaae}'),
    ("window-active", '\u{ec72}'),
    ("window-compact", '\u{ec97}'),
    ("word-wrap", '\u{eb80}'),
    ("workspace-trusted", '\u{ebc1}'),
    ("workspace-unknown", '\u{ebc3}'),
    ("workspace-untrusted", '\u{ebc2}'),
    ("worktree", '\u{ec7e}'),
    ("worktree-compact", '\u{ecbd}'),
    ("worktree-small", '\u{ec7d}'),
    ("wrench", '\u{eb65}'),
    ("wrench-subaction", '\u{eb65}'),
    ("x", '\u{ea76}'),
    ("zap", '\u{ea86}'),
    ("zoom-in", '\u{eb81}'),
    ("zoom-out", '\u{eb82}'),
];

/// Glyph for a Codicon name such as `git-branch` from the built-in Codicons table.
pub fn codicon(name: &str) -> Option<char> {
    CODICONS
        .binary_search_by(|(n, _)| (*n).cmp(name))
        .ok()
        .map(|i| CODICONS[i].1)
}

fn active_product_icon_theme_slot() -> &'static RwLock<Option<Arc<ProductIconTheme>>> {
    static ACTIVE: OnceLock<RwLock<Option<Arc<ProductIconTheme>>>> = OnceLock::new();
    ACTIVE.get_or_init(|| RwLock::new(None))
}

/// Set or clear the process-wide active [`ProductIconTheme`] used to override Codicon glyphs
/// and custom product icon font families across all workbench and editor UI surfaces.
pub fn set_active_product_icon_theme(theme: Option<Arc<ProductIconTheme>>) {
    let mut guard = active_product_icon_theme_slot()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    *guard = theme;
}

/// Return the currently active [`ProductIconTheme`], if any.
pub fn active_product_icon_theme() -> Option<Arc<ProductIconTheme>> {
    active_product_icon_theme_slot()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// Resolve a Codicon / product icon `name` against an explicit optional [`ProductIconTheme`],
/// returning `(glyph, font_family)`. When `product_theme` defines an override for `name`, its
/// `fontCharacter` and `fontId` (or the theme's primary declared font, falling back to
/// [`CODICON_FONT_FAMILY`]) take precedence over the built-in Codicons table.
pub fn resolve_codicon_with_theme(
    name: &str,
    product_theme: Option<&ProductIconTheme>,
) -> Option<(char, String)> {
    if let Some(theme) = product_theme {
        if let Some((glyph, font_id)) = theme.resolve_glyph(name) {
            let family = match font_id {
                Some(id) if !id.trim().is_empty() && !id.eq_ignore_ascii_case(CODICON_FONT_FAMILY) => {
                    id
                }
                _ => CODICON_FONT_FAMILY.to_string(),
            };
            return Some((glyph, family));
        }
    }
    codicon(name).map(|glyph| (glyph, CODICON_FONT_FAMILY.to_string()))
}

/// Resolve a Codicon / product icon `name` honoring [`active_product_icon_theme`].
pub fn resolve_codicon(name: &str) -> Option<(char, String)> {
    let active = active_product_icon_theme();
    resolve_codicon_with_theme(name, active.as_deref())
}

/// Animation modifier parsed from a `$(name~modifier)` Codicon reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodiconModifier {
    /// Continuous 360° clockwise rotation every 1.5s (`~spin`, matching VS Code CSS).
    Spin,
    /// Discrete 8-step (45° per step) clockwise rotation every 1.0s (`~pulse`, matching VS Code CSS).
    Pulse,
}

impl CodiconModifier {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "spin" => Some(Self::Spin),
            "pulse" => Some(Self::Pulse),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spin => "spin",
            Self::Pulse => "pulse",
        }
    }
}

/// One piece of a label containing `$(name)` icon references.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelSegment<'a> {
    Text(&'a str),
    Icon { name: &'a str, glyph: char },
}

/// Rich label segment preserving optional `~spin` / `~pulse` animation modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimatedLabelSegment<'a> {
    Text(&'a str),
    Icon {
        name: &'a str,
        glyph: char,
        modifier: Option<CodiconModifier>,
    },
}

/// Split a label into text and icon segments against an explicit optional [`ProductIconTheme`],
/// preserving `~spin` and `~pulse` modifiers.
pub fn parse_label_animated_with_theme<'a>(
    label: &'a str,
    product_theme: Option<&ProductIconTheme>,
) -> Vec<AnimatedLabelSegment<'a>> {
    let mut segments = Vec::new();
    let mut text_start = 0;
    let mut search = 0;
    while let Some(found) = label[search..].find("$(") {
        let start = search + found;
        let Some(len) = label[start + 2..].find(')') else {
            break;
        };
        let end = start + 2 + len;
        let reference = &label[start + 2..end];
        let mut parts = reference.split('~');
        let name = parts.next().unwrap_or(reference);
        let modifier = parts.next().and_then(CodiconModifier::parse);
        let Some((glyph, _)) = resolve_codicon_with_theme(name, product_theme) else {
            search = start + 2;
            continue;
        };
        if start > text_start {
            segments.push(AnimatedLabelSegment::Text(&label[text_start..start]));
        }
        segments.push(AnimatedLabelSegment::Icon {
            name,
            glyph,
            modifier,
        });
        text_start = end + 1;
        search = end + 1;
    }
    if text_start < label.len() {
        segments.push(AnimatedLabelSegment::Text(&label[text_start..]));
    }
    segments
}

/// Split a label into text and icon segments, honoring [`active_product_icon_theme`] and
/// preserving `~spin` and `~pulse` modifiers.
pub fn parse_label_animated(label: &str) -> Vec<AnimatedLabelSegment<'_>> {
    let active = active_product_icon_theme();
    parse_label_animated_with_theme(label, active.as_deref())
}

/// Returns `true` when `label` contains at least one `~spin` or `~pulse` Codicon.
pub fn label_has_animation(label: &str) -> bool {
    parse_label_animated(label).into_iter().any(|seg| {
        matches!(
            seg,
            AnimatedLabelSegment::Icon {
                modifier: Some(_),
                ..
            }
        )
    })
}

/// Compute the 2D rotation transform for a `~spin` or `~pulse` Codicon around `pivot` at `elapsed_secs`.
pub fn codicon_modifier_transform(
    modifier: CodiconModifier,
    elapsed_secs: f32,
    pivot: crate::render::geometry::Point,
) -> crate::render::geometry::Transform2D {
    let t = if elapsed_secs.is_finite() {
        elapsed_secs
    } else {
        0.0
    };
    let angle = match modifier {
        CodiconModifier::Spin => {
            let phase = (t / 1.5).rem_euclid(1.0);
            phase * std::f32::consts::TAU
        }
        CodiconModifier::Pulse => {
            let step = ((t.rem_euclid(1.0)) * 8.0).floor();
            (step / 8.0) * std::f32::consts::TAU
        }
    };
    crate::render::geometry::Transform2D::rotate_around(angle, pivot)
}

/// Split a label into text and icon segments. Unknown names stay literal text; `~spin` and
/// `~pulse` modifiers are accepted (use [`parse_label_animated`] to inspect them).
pub fn parse_label(label: &str) -> Vec<LabelSegment<'_>> {
    parse_label_animated(label)
        .into_iter()
        .map(|seg| match seg {
            AnimatedLabelSegment::Text(t) => LabelSegment::Text(t),
            AnimatedLabelSegment::Icon { name, glyph, .. } => LabelSegment::Icon { name, glyph },
        })
        .collect()
}

/// Measure the rendered pixel width of a `$(name)`-aware label using `font` for text
/// segments and [`CODICON_FONT_FAMILY`] for Codicon icon glyphs.
pub fn measure_label_width(
    label: &str,
    font: &crate::render::font::FontMetrics,
    font_size: f32,
) -> f32 {
    measure_label_width_styled(label, font, font_size, false, false)
}

/// Variant of [`measure_label_width`] taking explicit `bold` and `italic` flags.
pub fn measure_label_width_styled(
    label: &str,
    font: &crate::render::font::FontMetrics,
    font_size: f32,
    bold: bool,
    italic: bool,
) -> f32 {
    if label.is_empty() || !font.is_finite() || !font_size.is_finite() || font_size <= 0.0 {
        return 0.0;
    }
    let active = active_product_icon_theme();
    let mut width = 0.0_f32;
    let mut glyph_buf = [0u8; 4];
    for segment in parse_label_animated_with_theme(label, active.as_deref()) {
        match segment {
            AnimatedLabelSegment::Text(text) => {
                width += font.measure_styled_text(text, &font.font_family, font_size, bold, italic);
            }
            AnimatedLabelSegment::Icon { name, glyph, .. } => {
                let (resolved_glyph, family) = resolve_codicon_with_theme(name, active.as_deref())
                    .unwrap_or_else(|| (glyph, CODICON_FONT_FAMILY.to_string()));
                let icon_str = resolved_glyph.encode_utf8(&mut glyph_buf);
                width += font.measure_styled_text(icon_str, &family, font_size, false, false);
            }
        }
    }
    width
}

/// Truncate a `$(name)`-aware label with `"..."` to fit within `max_width` pixels without
/// slicing inside a `$(name)` icon token.
pub fn truncate_label_to_width(
    label: &str,
    max_width: f32,
    font: &crate::render::font::FontMetrics,
    font_size: f32,
) -> String {
    if label.is_empty() || !max_width.is_finite() || max_width <= 0.0 || !font.is_finite() {
        return String::new();
    }
    if measure_label_width(label, font, font_size) <= max_width {
        return label.to_string();
    }
    let ellipsis = "...";
    let ellipsis_w = font.text_width_sized(ellipsis, font_size);
    if max_width <= ellipsis_w {
        return ellipsis.to_string();
    }
    let budget = max_width - ellipsis_w;
    let mut out = String::new();
    let mut cur_w = 0.0_f32;
    let mut glyph_buf = [0u8; 4];
    let active = active_product_icon_theme();
    for segment in parse_label_animated_with_theme(label, active.as_deref()) {
        match segment {
            AnimatedLabelSegment::Icon {
                name,
                glyph,
                modifier,
            } => {
                let (resolved_glyph, family) = resolve_codicon_with_theme(name, active.as_deref())
                    .unwrap_or_else(|| (glyph, CODICON_FONT_FAMILY.to_string()));
                let icon_str = resolved_glyph.encode_utf8(&mut glyph_buf);
                let w = font.measure_styled_text(icon_str, &family, font_size, false, false);
                if cur_w + w <= budget {
                    out.push_str("$(");
                    out.push_str(name);
                    if let Some(m) = modifier {
                        out.push('~');
                        out.push_str(m.as_str());
                    }
                    out.push(')');
                    cur_w += w;
                } else {
                    out.push_str(ellipsis);
                    return out;
                }
            }
            AnimatedLabelSegment::Text(text) => {
                for ch in text.chars() {
                    let mut ch_buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut ch_buf);
                    let w =
                        font.measure_styled_text(s, &font.font_family, font_size, false, false);
                    if cur_w + w <= budget {
                        out.push(ch);
                        cur_w += w;
                    } else {
                        out.push_str(ellipsis);
                        return out;
                    }
                }
            }
        }
    }
    out
}

/// Variant of [`push_label_glyph_runs_animated`] taking an explicit optional [`ProductIconTheme`].
#[allow(clippy::too_many_arguments)]
pub fn push_label_glyph_runs_with_product_theme(
    scene: &mut crate::render::scene::Scene,
    label: &str,
    origin: crate::render::geometry::Point,
    bounds: crate::render::geometry::Rect,
    font: &crate::render::font::FontMetrics,
    font_size: f32,
    color: crate::render::color::Rgba,
    bold: bool,
    italic: bool,
    underline: bool,
    animation_time_secs: f32,
    product_theme: Option<&ProductIconTheme>,
) -> f32 {
    if label.is_empty()
        || !font.is_finite()
        || !origin.x.is_finite()
        || !origin.y.is_finite()
        || !bounds.is_finite()
        || !font_size.is_finite()
        || font_size <= 0.0
    {
        return 0.0;
    }
    let mut cur_x = origin.x;
    let mut glyph_buf = [0u8; 4];
    for segment in parse_label_animated_with_theme(label, product_theme) {
        match segment {
            AnimatedLabelSegment::Text(text) => {
                let w = font.measure_styled_text(text, &font.font_family, font_size, bold, italic);
                let run = crate::render::scene::GlyphRun::new(
                    text.to_string(),
                    crate::render::geometry::Point::new(cur_x, origin.y),
                    bounds,
                    color,
                    font_size,
                )
                .with_font_metrics(font)
                .with_style(bold, italic, underline);
                scene.push_finite_text(run);
                cur_x += w;
            }
            AnimatedLabelSegment::Icon {
                name,
                glyph,
                modifier,
            } => {
                let (resolved_glyph, family) = resolve_codicon_with_theme(name, product_theme)
                    .unwrap_or_else(|| (glyph, CODICON_FONT_FAMILY.to_string()));
                let icon_str = resolved_glyph.encode_utf8(&mut glyph_buf);
                let w = font.measure_styled_text(icon_str, &family, font_size, false, false);
                let run = crate::render::scene::GlyphRun::new(
                    icon_str.to_string(),
                    crate::render::geometry::Point::new(cur_x, origin.y),
                    bounds,
                    color,
                    font_size,
                )
                .with_font_family(&family)
                .with_line_height(font.line_height)
                .with_style(false, false, underline);
                if let Some(m) = modifier {
                    let pivot = crate::render::geometry::Point::new(
                        cur_x + w * 0.5,
                        origin.y + font.line_height * 0.5,
                    );
                    let xform = codicon_modifier_transform(m, animation_time_secs, pivot);
                    scene.push_finite_transform(xform);
                    scene.push_finite_text(run);
                    scene.pop_transform();
                } else {
                    scene.push_finite_text(run);
                }
                cur_x += w;
            }
        }
    }
    cur_x - origin.x
}

/// Split `label` with [`parse_label_animated`] and emit [`crate::render::scene::GlyphRun`] nodes,
/// honoring [`active_product_icon_theme`] and wrapping `~spin` and `~pulse` Codicons in
/// [`crate::render::scene::SceneNode::PushTransform`] / [`crate::render::scene::SceneNode::PopTransform`]
/// around the icon center at `animation_time_secs`.
#[allow(clippy::too_many_arguments)]
pub fn push_label_glyph_runs_animated(
    scene: &mut crate::render::scene::Scene,
    label: &str,
    origin: crate::render::geometry::Point,
    bounds: crate::render::geometry::Rect,
    font: &crate::render::font::FontMetrics,
    font_size: f32,
    color: crate::render::color::Rgba,
    bold: bool,
    italic: bool,
    underline: bool,
    animation_time_secs: f32,
) -> f32 {
    let active = active_product_icon_theme();
    push_label_glyph_runs_with_product_theme(
        scene,
        label,
        origin,
        bounds,
        font,
        font_size,
        color,
        bold,
        italic,
        underline,
        animation_time_secs,
        active.as_deref(),
    )
}

/// Split `label` with [`parse_label`] and emit [`crate::render::scene::GlyphRun`] nodes,
/// rendering `$(name)` references using [`CODICON_FONT_FAMILY`] and text segments using
/// `font`. Returns the total measured horizontal advance width emitted.
#[allow(clippy::too_many_arguments)]
pub fn push_label_glyph_runs(
    scene: &mut crate::render::scene::Scene,
    label: &str,
    origin: crate::render::geometry::Point,
    bounds: crate::render::geometry::Rect,
    font: &crate::render::font::FontMetrics,
    font_size: f32,
    color: crate::render::color::Rgba,
    bold: bool,
    italic: bool,
    underline: bool,
) -> f32 {
    push_label_glyph_runs_animated(
        scene,
        label,
        origin,
        bounds,
        font,
        font_size,
        color,
        bold,
        italic,
        underline,
        0.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_push_label_glyph_runs_splits_codicons_and_advances() {
        let font = crate::render::font::FontMetrics::default_ui();
        let mut scene = crate::render::scene::Scene::new();
        let bounds = crate::render::geometry::Rect::from_xywh(10.0, 4.0, 200.0, 20.0);
        let width = push_label_glyph_runs(
            &mut scene,
            "$(git-branch) main",
            crate::render::geometry::Point::new(10.0, 4.0),
            bounds,
            &font,
            font.font_size,
            crate::render::color::Rgba::white(),
            false,
            false,
            false,
        );
        let runs = scene.glyph_runs();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].font_family, CODICON_FONT_FAMILY);
        assert_eq!(runs[0].text, codicon("git-branch").unwrap().to_string());
        assert_eq!(runs[1].font_family, font.font_family);
        assert_eq!(runs[1].text, " main");
        assert!(runs[1].origin.x > runs[0].origin.x);
        assert!(width > 0.0);
        assert_eq!(
            measure_label_width("$(git-branch) main", &font, font.font_size),
            width
        );
    }

    #[test]
    fn test_truncate_label_with_icons_preserves_icon_tokens() {
        let font = crate::render::font::FontMetrics::default_monospace();
        let truncated = truncate_label_to_width(
            "$(git-branch) very-long-branch-name",
            font.char_width * 8.0,
            &font,
            font.font_size,
        );
        assert!(truncated.starts_with("$(git-branch) "));
        assert!(truncated.ends_with("..."));
        assert!(!SETI_FONT_BYTES.is_empty());
        assert_eq!(SETI_FONT_FAMILY, "seti");
    }

    #[test]
    fn test_codicon_table_is_sorted_and_resolves_names() {
        assert!(CODICONS.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(codicon("add"), Some('\u{ea60}'));
        assert_eq!(codicon("git-branch"), Some('\u{ec6f}'));
        assert_eq!(codicon("no-such-icon"), None);
    }

    #[test]
    fn test_parse_label_splits_icons_and_keeps_unknown_text() {
        let glyph = codicon("sync").unwrap();
        assert_eq!(
            parse_label("a $(sync~spin) $(nope) b"),
            vec![
                LabelSegment::Text("a "),
                LabelSegment::Icon {
                    name: "sync",
                    glyph
                },
                LabelSegment::Text(" $(nope) b"),
            ]
        );
        assert_eq!(
            parse_label("$(unclosed"),
            vec![LabelSegment::Text("$(unclosed")]
        );
        assert!(parse_label("").is_empty());
    }

    #[test]
    fn test_codicon_spin_and_pulse_modifiers_emit_transforms() {
        let sync_glyph = codicon("sync").unwrap();
        let loading_glyph = codicon("loading").unwrap();
        let parsed = parse_label_animated("$(sync~spin) $(loading~pulse) done");
        assert_eq!(
            parsed,
            vec![
                AnimatedLabelSegment::Icon {
                    name: "sync",
                    glyph: sync_glyph,
                    modifier: Some(CodiconModifier::Spin),
                },
                AnimatedLabelSegment::Text(" "),
                AnimatedLabelSegment::Icon {
                    name: "loading",
                    glyph: loading_glyph,
                    modifier: Some(CodiconModifier::Pulse),
                },
                AnimatedLabelSegment::Text(" done"),
            ]
        );
        assert!(label_has_animation("$(sync~spin)"));
        assert!(label_has_animation("$(loading~pulse)"));
        assert!(!label_has_animation("$(check) ok"));

        let font = crate::render::font::FontMetrics::default_ui();
        let mut scene = crate::render::scene::Scene::new();
        let bounds = crate::render::geometry::Rect::from_xywh(0.0, 0.0, 200.0, 20.0);
        push_label_glyph_runs_animated(
            &mut scene,
            "$(sync~spin) $(loading~pulse)",
            crate::render::geometry::Point::new(10.0, 4.0),
            bounds,
            &font,
            font.font_size,
            crate::render::color::Rgba::white(),
            false,
            false,
            false,
            0.375, // quarter-turn for spin (0.375 / 1.5 = 0.25 -> 90°), step 3 for pulse (135°)
        );
        let push_count = scene
            .nodes()
            .iter()
            .filter(|n| matches!(n, crate::render::scene::SceneNode::PushTransform(_)))
            .count();
        let pop_count = scene
            .nodes()
            .iter()
            .filter(|n| matches!(n, crate::render::scene::SceneNode::PopTransform))
            .count();
        assert_eq!(push_count, 2);
        assert_eq!(pop_count, 2);
        // Verify spin at t=0.375s is non-identity 90-degree rotation
        if let crate::render::scene::SceneNode::PushTransform(xform) = scene.nodes()[0] {
            assert!(!xform.is_identity());
            assert!(xform.m[0].abs() < 1e-4); // cos(pi/2) == 0
            assert!((xform.m[1] - 1.0).abs() < 1e-4); // sin(pi/2) == 1
        } else {
            panic!("expected PushTransform before spinning icon");
        }
    }

    #[test]
    fn test_product_icon_theme_overrides_codicon_glyph_and_font_family() {
        let product_theme = crate::theme::ThemeService::parse_product_icon_theme_json_with_base_dir(
            "fluent-product-icons",
            "Fluent Product Icons",
            Some(std::path::Path::new("/ext/fluent")),
            r##"{
                "fonts": [
                    {
                        "id": "fluent-icons",
                        "src": [{ "path": "./fluent.woff", "format": "woff" }],
                        "weight": "normal",
                        "style": "normal"
                    }
                ],
                "iconDefinitions": {
                    "beaker": { "fontCharacter": "\\F101" },
                    "rocket": { "fontCharacter": "\\F102", "fontId": "fluent-icons" },
                    "custom-brand-glyph": { "fontCharacter": "\\F1FF", "fontId": "fluent-icons" }
                }
            }"##,
        )
        .expect("parse product icon theme");

        // Isolated explicit override check
        assert_eq!(
            resolve_codicon_with_theme("beaker", Some(&product_theme)),
            Some(('\u{f101}', "fluent-icons".to_string()))
        );
        assert_eq!(
            resolve_codicon_with_theme("custom-brand-glyph", Some(&product_theme)),
            Some(('\u{f1ff}', "fluent-icons".to_string()))
        );
        // Unoverridden icons still fall back to built-in Codicon font
        assert_eq!(
            resolve_codicon_with_theme("add", Some(&product_theme)),
            Some(('\u{ea60}', CODICON_FONT_FAMILY.to_string()))
        );

        let font = crate::render::font::FontMetrics::default_ui();
        let bounds = crate::render::geometry::Rect::from_xywh(0.0, 0.0, 240.0, 20.0);
        let mut scene = crate::render::scene::Scene::new();
        push_label_glyph_runs_with_product_theme(
            &mut scene,
            "$(rocket) Launch $(add)",
            crate::render::geometry::Point::new(0.0, 0.0),
            bounds,
            &font,
            font.font_size,
            crate::render::color::Rgba::white(),
            false,
            false,
            false,
            0.0,
            Some(&product_theme),
        );
        let runs = scene.glyph_runs();
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0].font_family, "fluent-icons");
        assert_eq!(runs[0].text, "\u{f102}");
        assert_eq!(runs[1].text, " Launch ");
        assert_eq!(runs[2].font_family, CODICON_FONT_FAMILY);
        assert_eq!(runs[2].text, "\u{ea60}");

        // Active global ProductIconTheme check using unique icon names + RAII cleanup guard
        struct ClearGuard;
        impl Drop for ClearGuard {
            fn drop(&mut self) {
                set_active_product_icon_theme(None);
            }
        }
        let _guard = ClearGuard;
        set_active_product_icon_theme(Some(Arc::new(product_theme)));
        assert!(active_product_icon_theme().is_some());
        assert_eq!(
            resolve_codicon("custom-brand-glyph"),
            Some(('\u{f1ff}', "fluent-icons".to_string()))
        );
        let mut global_scene = crate::render::scene::Scene::new();
        push_label_glyph_runs(
            &mut global_scene,
            "$(beaker) Lab",
            crate::render::geometry::Point::new(0.0, 0.0),
            bounds,
            &font,
            font.font_size,
            crate::render::color::Rgba::white(),
            false,
            false,
            false,
        );
        let global_runs = global_scene.glyph_runs();
        assert_eq!(global_runs[0].font_family, "fluent-icons");
        assert_eq!(global_runs[0].text, "\u{f101}");
    }
}
