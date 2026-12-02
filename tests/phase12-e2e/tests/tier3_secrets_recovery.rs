//! Tier 3 E2E tests for Phase 12 M2: OS Keyring Encryption, Hot Exit & Crash Recovery.

use phase12_e2e::TempWorkspace;
use rustcode_app::cli::CliOptions;
use rustcode_app::crash_recovery::install_chained_panic_hook_for_target;
use rustcode_app::runtime::bootstrap_app;
use rustcode_platform::backups::BackupEntry;
use rustcode_platform::path_to_file_uri;
use rustcode_platform::{
    AppPaths, BackupService, OsKeyringSecretStorageBackend, SecretStorageBackend,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[test]
fn secret_storage_encrypts_envelope_and_migrates_legacy_plaintext() {
    let tmp = TempWorkspace::new("phase12_secrets");
    let secrets_dir = tmp.mkdir("secrets");
    let backend = OsKeyringSecretStorageBackend::file_backed_only("rustcode-test", &secrets_dir);

    backend
        .set_secret("ext.auth", "token-top-secret-999")
        .expect("store encrypted secret");
    let files: Vec<_> = std::fs::read_dir(&secrets_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    assert_eq!(files.len(), 1);
    let raw_on_disk = std::fs::read_to_string(&files[0]).unwrap();
    assert!(!raw_on_disk.contains("token-top-secret-999"));
    #[cfg(windows)]
    assert!(raw_on_disk.starts_with("RCSEC1:"));
    #[cfg(not(windows))]
    {
        assert!(raw_on_disk.starts_with("RCSEC0:"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&files[0]).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
    assert_eq!(
        backend.get_secret("ext.auth").unwrap().as_deref(),
        Some("token-top-secret-999")
    );

    // Transparent legacy migration on read
    // Secret files are named by the hex-encoded account (`encode_secret_filename`).
    let legacy_name: String = "legacy-key"
        .bytes()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        + ".sec";
    let legacy_file = secrets_dir.join(legacy_name);
    std::fs::write(&legacy_file, "legacy-plain-secret").unwrap();
    assert_eq!(
        backend.get_secret("legacy-key").unwrap().as_deref(),
        Some("legacy-plain-secret")
    );
    let migrated_raw = std::fs::read_to_string(&legacy_file).unwrap();
    assert!(!migrated_raw.contains("legacy-plain-secret"));
    assert!(migrated_raw.starts_with("RCSEC"));
}

#[test]
fn hot_exit_crash_hook_chaining_and_startup_recovery() {
    let tmp = TempWorkspace::new("phase12_crash_e2e");
    let user_data = tmp.mkdir("user-data");
    let extensions_dir = tmp.mkdir("extensions");
    let ws = tmp.mkdir("workspace");
    let file_path = tmp.write_file("workspace/main.rs", "fn main() {}\n");
    let file_uri = path_to_file_uri(&file_path);

    let opts = CliOptions {
        paths: vec![ws.clone()],
        user_data_dir: Some(user_data.clone()),
        extensions_dir: Some(extensions_dir.clone()),
        disable_extensions: true,
        ..CliOptions::default()
    };

    // 1. Hot Exit preserves dirty buffer on clean exit, and off clears it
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

        // Saving clears the backup
        restarted.window.open_file(&file_uri, "main.rs", "", false);
        assert!(restarted.window.save_active_file());
        assert!(restarted.window.backup_service.load_workspace_backups().is_empty());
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
    install_chained_panic_hook_for_target(
        app_paths.crashes_dir(),
        Arc::clone(&crash_backups),
    );

    let res = std::panic::catch_unwind(|| {
        panic!("phase12 forced panic");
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
    assert!(report_body.contains("phase12 forced panic"));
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
