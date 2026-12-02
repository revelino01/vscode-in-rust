//! Tier 4 E2E tests for Phase 12 M4: VS Code migration (settings, keybindings, snippets, tasks,
//! extension list) into a RustCode user data directory, then a RustCode bootstrap that uses them.

use phase12_e2e::TempWorkspace;
use rustcode_app::cli::{parse_cli_args, CliAction, CliOptions};
use rustcode_app::migration::{
    discover_installs, flatten_setting_keys, import_from, select_install, HostEnv, ImportOptions,
    ImportTarget,
};
use rustcode_app::runtime::bootstrap_app;
use rustcode_platform::AppPaths;

#[test]
fn import_from_fake_vscode_home_then_bootstrap_uses_imported_settings() {
    let tmp = TempWorkspace::new("phase12_migration");
    let home = tmp.mkdir("home");
    // Linux layout via XDG_CONFIG_HOME; the same code serves every OS through HostEnv.
    tmp.write_file(
        "home/.config/Code/User/settings.json",
        r#"{
            // VS Code writes JSONC
            "editor.fontSize": 19,
            "editor.tabSize": 2,
            "workbench.colorTheme": "Default Light+",
            "gitlens.codeLens.enabled": false,
        }"#,
    );
    tmp.write_file(
        "home/.config/Code/User/keybindings.json",
        r#"[ { "key": "ctrl+alt+n", "command": "workbench.action.files.newUntitledFile" } ]"#,
    );
    tmp.write_file(
        "home/.config/Code/User/snippets/rust.json",
        r##"{ "Test fn": { "prefix": "tfn", "body": ["#[test]", "fn $1() {", "    $0", "}"] } }"##,
    );
    tmp.write_file(
        "home/.vscode/extensions/extensions.json",
        r#"[ { "identifier": { "id": "tamasfe.even-better-toml" }, "version": "0.19.2" } ]"#,
    );
    let env = HostEnv {
        os: "linux".to_string(),
        home: Some(home.clone()),
        xdg_config_home: Some(home.join(".config")),
        ..HostEnv::default()
    };
    let installs = discover_installs(&env);
    assert_eq!(installs.len(), 1);
    let install = select_install(&installs, Some("code")).expect("stable VS Code found");

    let user_data = tmp.mkdir("rustcode-data");
    let extensions_dir = tmp.mkdir("rustcode-extensions");
    let app_paths = AppPaths::resolve(Some(&user_data), Some(&extensions_dir));
    let target = ImportTarget::from_app_paths(&app_paths);
    let known = flatten_setting_keys(
        &rustcode_platform::configuration::ConfigurationService::new().get_all(),
    );

    let report = import_from(&install, &target, ImportOptions::default(), &known);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.settings_imported, 4);
    assert!(report
        .unknown_settings
        .contains(&"gitlens.codeLens.enabled".to_string()));
    assert!(!report.unknown_settings.contains(&"editor.fontSize".to_string()));
    assert_eq!(report.keybindings_added, 1);
    assert_eq!(report.snippet_files, vec!["rust.json".to_string()]);
    assert_eq!(report.extensions.len(), 1);
    assert_eq!(report.extensions[0].id, "tamasfe.even-better-toml");

    // A RustCode start with that user data directory picks the imported settings up.
    let opts = CliOptions {
        user_data_dir: Some(user_data.clone()),
        extensions_dir: Some(extensions_dir.clone()),
        disable_extensions: true,
        ..CliOptions::default()
    };
    let mut app = bootstrap_app(&opts, false).expect("bootstrap with imported settings");
    assert_eq!(app.window.config.get::<u32>("editor.fontSize"), Some(19));
    assert_eq!(app.window.config.get::<u32>("editor.tabSize"), Some(2));
    assert_eq!(
        app.context.snippets.matching_prefix("rust", "tfn").len(),
        1,
        "imported user snippet is loaded"
    );
    app.runtime_loop.shutdown(&mut app.window);
}

#[test]
fn import_cli_flags_parse() {
    let CliAction::Run(opts) =
        parse_cli_args(["--import-vscode", "--from", "insiders", "--dry-run"]).unwrap()
    else {
        panic!("expected a run action");
    };
    assert!(opts.import_vscode);
    assert!(opts.dry_run);
    assert_eq!(opts.import_from.as_deref(), Some("insiders"));
}
