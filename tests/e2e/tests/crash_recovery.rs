//! Crash recovery & Hot Exit E2E tests (isolated `[[test]]` binary for process-global
//! `std::panic::set_hook` chaining).

use rustcode_app::cli::CliOptions;
use rustcode_app::crash_recovery::install_chained_panic_hook_for_target;
use rustcode_app::runtime::bootstrap_app;
use rustcode_e2e::TempWorkspace;
use rustcode_platform::backups::BackupEntry;
use rustcode_platform::path_to_file_uri;
use rustcode_platform::{AppPaths, BackupService};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[test]
fn hot_exit_crash_hook_chaining_and_startup_recovery() {
    let tmp = TempWorkspace::with_prefix("e2e_crash_recovery");
    let user_data = tmp.mkdir_all("user-data");
    let extensions_dir = tmp.mkdir_all("extensions");
    let ws = tmp.mkdir_all("workspace");
    let file_path = tmp.write_file("workspace/main.rs", "fn main() {}\n");
    let file_uri = path_to_file_uri(&file_path);

    let opts = CliOptions {
        paths: vec![ws.clone()],
        user_data_dir: Some(user_data.clone()),
        extensions_dir: Some(extensions_dir.clone()),
        disable_extensions: true,
        ..CliOptions::default()
    };

    // 1. Hot Exit preserves dirty buffer on clean exit, and saving clears the backup.
    {
        let mut app = bootstrap_app(&opts, false).unwrap();
        assert!(app.window.open_path(&file_path, false));
        if let Some(ed) = app.window.view.editor_area.active_editor_mut() {
            ed.insert_text("// dirty before quit\n");
        }
        app.window.view.editor_area.sync_dirty_states();
        app.window.sync_document_lifecycle();
        app.runtime_loop.shutdown(&mut app.window);
    }

    {
        let mut restarted = bootstrap_app(&opts, false).unwrap();
        let ed = restarted
            .window
            .view
            .editor_area
            .any_editor_for_uri(&file_uri)
            .unwrap();
        assert!(ed.is_dirty());
        assert_eq!(ed.text(), "// dirty before quit\nfn main() {}\n");

        // Saving clears the backup.
        restarted.window.open_file(&file_uri, "main.rs", "", false);
        assert!(restarted.window.save_active_file());
        assert!(restarted
            .window
            .backup_service
            .load_workspace_backups()
            .is_empty());
        restarted.runtime_loop.shutdown(&mut restarted.window);
    }

    // 2. Real std::panic::set_hook chaining, synchronous backup flush, crash report capture,
    // and startup recovery toast + report opening + buffer restore.
    let app_paths = AppPaths::resolve(Some(&user_data), Some(&extensions_dir));
    let crash_backups = Arc::new(BackupService::from_app_paths(&app_paths, Some(&ws)));
    crash_backups.stage_dirty(BackupEntry {
        uri: "untitled:Untitled-1".to_string(),
        title: "Untitled-1".to_string(),
        file_path: None,
        is_untitled: true,
        encoding: "UTF-8 with BOM".to_string(),
        eol: "CRLF".to_string(),
        version: 4,
        content: "unsaved before abort\r\n".to_string(),
        updated_at_epoch_secs: 1_700_000_123,
    });

    static PREV_HOOK_CALLED: AtomicBool = AtomicBool::new(false);
    std::panic::set_hook(Box::new(|_| {
        PREV_HOOK_CALLED.store(true, Ordering::SeqCst);
    }));
    install_chained_panic_hook_for_target(app_paths.crashes_dir(), Arc::clone(&crash_backups));

    let res = std::panic::catch_unwind(|| {
        panic!("e2e forced panic");
    });
    assert!(res.is_err());
    assert!(PREV_HOOK_CALLED.load(Ordering::SeqCst));

    let crash_files: Vec<_> = std::fs::read_dir(app_paths.crashes_dir())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("txt"))
        .collect();
    assert_eq!(crash_files.len(), 1);
    let report_body = std::fs::read_to_string(&crash_files[0]).unwrap();
    assert!(report_body.contains("e2e forced panic"));
    assert!(report_body.contains("Backups Flushed: 1"));
    assert!(report_body.contains("Backtrace:"));
    assert!(report_body.contains("RustCode Version:"));

    let mut recovered = bootstrap_app(&opts, false).unwrap();
    assert!(recovered
        .window
        .view
        .notifications
        .notifications()
        .iter()
        .any(|n| n.id == "builtin:crashRecovery"));
    let restored = recovered
        .window
        .view
        .editor_area
        .any_editor_for_uri("untitled:Untitled-1")
        .expect("restored untitled buffer");
    assert!(restored.is_dirty());
    assert_eq!(restored.text(), "unsaved before abort\r\n");

    recovered.window.handle_notification_action(
        rustcode_workbench::NotificationUiAction::SelectAction {
            id: "builtin:crashRecovery".to_string(),
            action_title: "Open Crash Report".to_string(),
        },
    );
    let report_uri = path_to_file_uri(&crash_files[0]);
    assert!(recovered
        .window
        .view
        .editor_area
        .any_editor_for_uri(&report_uri)
        .is_some());
    recovered.runtime_loop.shutdown(&mut recovered.window);
}
