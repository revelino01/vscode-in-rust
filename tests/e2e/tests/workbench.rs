//! Cross-crate Workbench E2E test binary (`workbench`).
//!
//! Organized by feature domain:
//! - `editor`: editor editing, encodings, ripgrep, Tree-sitter, Find/Replace, QuickInput,
//!   syntax grammars, sticky scroll, rainbow brackets, 100 MB virtualization, snippets, lang-config.
//! - `protocols`: LSP refactoring/semantic tokens/hierarchies, mock stdio LSP/DAP, Git CLI,
//!   real-git branches/stash/tags/blame/3-way merge, `tasks.json` + Problems.
//! - `chrome_and_desktop`: framing/codec, render quads/atlas/clip/`TextShaper`/`winit`,
//!   SQLite storage, PTY/VT100/Webview/`Wry`, chrome/DnD/multi-window/IPC, Explorer CRUD,
//!   notifications, Testing sidebar, contributed TreeViews.
//! - `a11y_i18n_trust`: AccessKit, IME, High Contrast, German i18n, Workspace Trust &
//!   Restricted Mode, Webview `localResourceRoots`, remote `fs.*` sandbox, VS Code migration,
//!   and secret storage envelope encryption.

mod workbench {
    mod a11y_i18n_trust;
    mod chrome_and_desktop;
    mod editor;
    mod protocols;
}
