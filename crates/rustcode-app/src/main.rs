//! RustCode application binary entry point.

// Release builds of the desktop app are GUI programs on Windows, so starting RustCode from
// Explorer or a shortcut opens no console window beside it (VS Code ships the same way).
#![cfg_attr(
    all(windows, not(debug_assertions), feature = "desktop"),
    windows_subsystem = "windows"
)]

use rustcode_app::cli::{
    capture_stdin_to_temp_file, collect_status_diagnostics, format_status_report,
    parse_env_args, parse_extension_install_target, resolve_shell_integration_path, usage_text,
    version_text, CliAction, CliOptions, ExtensionInstallTarget, ResolvedCliPaths,
    ServeWebOptions, StartupMode,
};
use rustcode_app::runtime::{bootstrap_app, build_configured_extension_installer};
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::os_ux::AppPaths;
use rustcode_platform::render::MockRenderSurface;
use std::io::BufRead;
use std::path::PathBuf;
use std::process::ExitCode;

/// Maximum bytes read from piped stdin (`rustcode -`).
const MAX_STDIN_CAPTURE_BYTES: usize = 16 * 1024 * 1024;

/// RAII cleanup guard for the temp file produced by `rustcode -`.
struct StdinTempFileGuard(Option<PathBuf>);

impl Drop for StdinTempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn load_cli_configuration(paths: &AppPaths) -> ConfigurationService {
    let config = ConfigurationService::new();
    if paths.settings_file.is_file() {
        let _ = config.load_user_settings_from_disk(&paths.settings_file);
    }
    config
}

fn is_loopback_bind_host(host: &str) -> bool {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn run_headless(opts: &CliOptions) -> ExitCode {
    println!("=======================================================");
    println!(" RustCode (vscode-in-rust) — 100% Vibe Coded in Rust ");
    println!(" High-performance, lightweight VS Code rewrite        ");
    println!("=======================================================");

    if opts.verbose {
        eprintln!(
            "[rustcode] log level={:?} specs={}",
            opts.effective_global_log_level(),
            opts.log_specs.len()
        );
    }

    let mut app = match bootstrap_app(opts, false) {
        Ok(app) => app,
        Err(err) => {
            eprintln!("Bootstrap error: {err}");
            return ExitCode::from(1);
        }
    };

    let font_size: u32 = app.context.config.get("editor.fontSize").unwrap_or(14);
    println!(
        "Theme: {} ({:?})",
        app.window.theme.current().name,
        app.window.theme.current().kind
    );
    println!("Editor Font Size: {}", font_size);
    println!("Active Sidebar: {}", app.window.view.layout.active_sidebar_view);

    if let Ok(res) = app
        .context
        .commands
        .execute("workbench.action.toggleSidebar", None)
    {
        println!("Executed builtin command: {}", res);
    }

    app.runtime_loop.tick(&mut app.window);
    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let scene = app.window.render(&mut surface);
    println!(
        "Rendered GPUI Scene: {} quads, {} text runs",
        scene.quads().len(),
        scene.glyph_runs().len()
    );

    if opts.wait && opts.verbose {
        eprintln!("[rustcode] --wait completed for headless session");
    }

    app.runtime_loop.shutdown(&mut app.window);
    println!("Bootstrap completed successfully.");
    ExitCode::SUCCESS
}

/// `rustcode --import-vscode [--from SOURCE] [--dry-run]`.
fn run_import_vscode(opts: &CliOptions, app_paths: &AppPaths) -> ExitCode {
    use rustcode_app::migration::{
        build_install_picker_items, discover_installs, flatten_setting_keys, format_install_picker,
        import_from, install_extensions, pick_install_by_selection, select_install, HostEnv,
        ImportOptions, ImportTarget,
    };

    let env = HostEnv::from_process();
    let installs = discover_installs(&env);
    let install = if opts.import_from.is_none() && installs.len() > 1 {
        let items = build_install_picker_items(&env);
        println!("{}", format_install_picker(&items));
        let mut selection = String::new();
        let read_ok = std::io::stdin().lock().read_line(&mut selection).is_ok();
        let trimmed = selection.trim();
        if !read_ok || trimmed.is_empty() {
            eprintln!(
                "Multiple VS Code installations found. Re-run with --from <source> or enter a selection number."
            );
            return ExitCode::from(1);
        }
        match pick_install_by_selection(&items, trimmed) {
            Some(chosen) => chosen,
            None => {
                eprintln!("Invalid VS Code installation selection '{trimmed}'.");
                return ExitCode::from(1);
            }
        }
    } else {
        match select_install(&installs, opts.import_from.as_deref()) {
            Some(found) => found,
            None => {
                match opts.import_from.as_deref() {
                    Some(from) => {
                        eprintln!("No VS Code installation or User directory matches '{from}'.")
                    }
                    None => {
                        eprintln!("No VS Code, VS Code Insiders or VSCodium user data was found.")
                    }
                }
                return ExitCode::from(1);
            }
        }
    };

    let target = ImportTarget::from_app_paths(app_paths);
    let config = load_cli_configuration(app_paths);
    let defaults = ConfigurationService::new().get_all();
    let known = flatten_setting_keys(&defaults);
    let options = ImportOptions {
        dry_run: opts.dry_run,
        ..ImportOptions::default()
    };
    let report = import_from(&install, &target, options, &known);
    println!("{}", report.summary());

    if !opts.dry_run && !opts.disable_extensions && !report.extensions.is_empty() {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                eprintln!("Cannot start the extension installer: {err}");
                return ExitCode::from(1);
            }
        };
        let installer = build_configured_extension_installer(app_paths, &config);
        let (installed, unavailable) =
            runtime.block_on(install_extensions(&installer, &report.extensions));
        println!("Installed {} extension(s) from Open VSX.", installed.len());
        for (id, reason) in &unavailable {
            println!("  not installed: {id} ({reason})");
        }
    } else if opts.dry_run && !report.extensions.is_empty() {
        for ext in &report.extensions {
            println!("  would install: {}", ext.id);
        }
    }

    if report.errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// Handle `--list-extensions`, `--install-extension`, `--uninstall-extension`, `--update-extensions`.
fn run_extension_cli(opts: &CliOptions, app_paths: &AppPaths) -> ExitCode {
    let config = load_cli_configuration(app_paths);
    let installer = build_configured_extension_installer(app_paths, &config);
    let mut failed = false;

    let needs_runtime = !opts.install_extensions.is_empty() || opts.update_extensions;
    let runtime = if needs_runtime {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => Some(rt),
            Err(err) => {
                eprintln!("Cannot start async runtime: {err}");
                return ExitCode::from(1);
            }
        }
    } else {
        None
    };

    for spec in &opts.install_extensions {
        match parse_extension_install_target(spec) {
            Ok(ExtensionInstallTarget::VsixPath(path)) => {
                match installer.install_from_vsix_file(&path) {
                    Ok(loaded) => {
                        println!(
                            "Extension '{}' v{} was successfully installed.",
                            loaded.id(),
                            loaded.manifest.version
                        );
                    }
                    Err(err) => {
                        eprintln!("Failed to install VSIX '{}': {err}", path.display());
                        failed = true;
                    }
                }
            }
            Ok(ExtensionInstallTarget::Marketplace { id, version }) => {
                let Some((ns, name)) = id.split_once('.') else {
                    eprintln!("Invalid extension identifier '{id}'.");
                    failed = true;
                    continue;
                };
                if !opts.force
                    && version.is_none()
                    && installer
                        .list_installed()
                        .iter()
                        .any(|e| e.id().eq_ignore_ascii_case(&id))
                {
                    println!(
                        "Extension '{id}' is already installed. Use '--force' to reinstall or update."
                    );
                    continue;
                }
                let Some(ref rt) = runtime else {
                    failed = true;
                    continue;
                };
                let res = if let Some(ref ver) = version {
                    rt.block_on(installer.install_specific_version(ns, name, ver, false))
                } else {
                    rt.block_on(installer.install_from_marketplace_with_options(
                        ns,
                        name,
                        None,
                        opts.pre_release,
                    ))
                };
                match res {
                    Ok(loaded) => {
                        println!(
                            "Extension '{}' v{} was successfully installed.",
                            loaded.id(),
                            loaded.manifest.version
                        );
                    }
                    Err(err) => {
                        eprintln!("Failed to install '{spec}': {err}");
                        failed = true;
                    }
                }
            }
            Err(err) => {
                eprintln!("{err}");
                failed = true;
            }
        }
    }

    for id in &opts.uninstall_extensions {
        match installer.uninstall_by_id(id) {
            Ok(true) => println!("Extension '{id}' was successfully uninstalled!"),
            Ok(false) => {
                eprintln!("Extension '{id}' is not installed.");
                failed = true;
            }
            Err(err) => {
                eprintln!("Failed to uninstall '{id}': {err}");
                failed = true;
            }
        }
    }

    if opts.update_extensions {
        if let Some(ref rt) = runtime {
            match rt.block_on(
                rustcode_ext_host::marketplace::ExtensionAutoUpdater::check_for_updates(
                    &installer,
                    Some(&config),
                ),
            ) {
                Ok(updates) if updates.is_empty() => {
                    println!("All extensions are up to date.");
                }
                Ok(updates) => {
                    let (applied, notifications) = rt.block_on(
                        rustcode_ext_host::marketplace::ExtensionAutoUpdater::apply_updates(
                            &installer, &updates, true, false,
                        ),
                    );
                    println!("Updated {} extension(s).", applied.len());
                    for n in notifications {
                        if let Some(err) = n.error {
                            eprintln!("  failed {}: {err}", n.id);
                            failed = true;
                        } else if n.applied {
                            println!("  updated {} ({} -> {})", n.id, n.from_version, n.to_version);
                        } else if n.skipped_pinned {
                            println!("  skipped pinned {} ({})", n.id, n.from_version);
                        }
                    }
                }
                Err(err) => {
                    eprintln!("Failed to check for extension updates: {err}");
                    failed = true;
                }
            }
        }
    }

    if opts.list_extensions {
        let cat_filter = opts
            .extension_category
            .as_deref()
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty());
        let mut installed = installer.list_installed();
        installed.sort_by_key(|a| a.id().to_ascii_lowercase());
        for ext in installed {
            if let Some(ref want_cat) = cat_filter {
                let matches_cat = ext
                    .manifest
                    .categories
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(want_cat));
                if !matches_cat {
                    continue;
                }
            }
            if opts.show_versions {
                println!("{}@{}", ext.id(), ext.manifest.version);
            } else {
                println!("{}", ext.id());
            }
        }
    }

    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Handle `rustcode serve-web [...]`.
fn run_serve_web(web: &ServeWebOptions, app_paths: &AppPaths) -> ExitCode {
    if !web.accept_server_license_terms {
        eprintln!(
            "Refusing to start serve-web without '--accept-server-license-terms'."
        );
        return ExitCode::from(2);
    }

    let loopback = is_loopback_bind_host(&web.host);
    if !loopback && web.without_connection_token {
        eprintln!(
            "Refusing to bind serve-web on non-loopback host '{}' with '--without-connection-token'.",
            web.host
        );
        return ExitCode::from(2);
    }

    let token = if web.without_connection_token {
        None
    } else if let Some(ref explicit) = web.connection_token {
        Some(explicit.clone())
    } else if let Some(ref token_file) = web.connection_token_file {
        match std::fs::read_to_string(token_file) {
            Ok(raw) => {
                let trimmed = raw.trim().to_string();
                if trimmed.is_empty() {
                    eprintln!("Connection token file '{}' is empty.", token_file.display());
                    return ExitCode::from(2);
                }
                Some(trimmed)
            }
            Err(err) => {
                eprintln!(
                    "Failed to read connection token file '{}': {err}",
                    token_file.display()
                );
                return ExitCode::from(1);
            }
        }
    } else {
        match rustcode_remote::generate_connection_token() {
            Ok(t) => Some(t),
            Err(err) => {
                eprintln!("Failed to generate connection token: {err}");
                return ExitCode::from(1);
            }
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("Failed to initialize serve-web runtime: {err}");
            return ExitCode::from(1);
        }
    };

    let base_path = web
        .server_base_path
        .as_deref()
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty())
        .map(|s| format!("/{s}"))
        .unwrap_or_default();

    let trimmed_host = web.host.trim();
    let bind_addr = if trimmed_host.contains(':') && !trimmed_host.starts_with('[') {
        format!("[{trimmed_host}]:{}", web.port)
    } else {
        format!("{trimmed_host}:{}", web.port)
    };
    let server_cfg = rustcode_remote::ServerConfig {
        connection_token: token.clone(),
        extensions_dir: Some(app_paths.extensions_dir.clone()),
        ..Default::default()
    };

    rt.block_on(async move {
        let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
            Ok(l) => l,
            Err(err) => {
                eprintln!("Failed to bind serve-web on '{bind_addr}': {err}");
                return ExitCode::from(1);
            }
        };
        let local_addr = listener.local_addr().ok();
        let addr_display = local_addr
            .map(|a| a.to_string())
            .unwrap_or_else(|| bind_addr.clone());
        match &token {
            Some(tok) => println!(
                "Web server available at http://{addr_display}{base_path}/?tkn={tok}"
            ),
            None => println!("Web server available at http://{addr_display}{base_path}/"),
        }
        let server = rustcode_remote::RemoteServer::new(server_cfg);
        if let Err(err) = server.serve_tcp(listener).await {
            eprintln!("serve-web error: {err}");
            return ExitCode::from(1);
        }
        ExitCode::SUCCESS
    })
}

fn dispatch_run(mut opts: CliOptions) -> ExitCode {
    let resolved: ResolvedCliPaths = match opts.resolve_app_paths() {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Failed to resolve application paths: {err}");
            return ExitCode::from(1);
        }
    };
    // Keep any `--transient` session directory alive until this function returns.
    let _transient_guard = resolved.transient_guard;
    let app_paths = resolved.paths;
    // Pin resolved directories onto `opts` so downstream `bootstrap_app` / `run_desktop_app`
    // share the exact same transient or portable paths instead of creating a second directory.
    opts.user_data_dir = Some(app_paths.user_data_dir.clone());
    opts.extensions_dir = Some(app_paths.extensions_dir.clone());
    opts.transient = false;

    // Best-effort cleanup of leftover staged updater files (never fails on locked files).
    let _ = rustcode_app::updater::cleanup_current_install_leftovers(Some(
        &app_paths.user_data_dir.join("updates"),
    ));

    if let Some(ref shell) = opts.locate_shell_integration_path {
        let base_dir = app_paths.user_data_dir.join("shell-integration");
        return match resolve_shell_integration_path(shell, Some(&base_dir)) {
            Ok(path) => {
                println!("{}", path.display());
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("{err}");
                ExitCode::from(1)
            }
        };
    }

    if opts.status {
        let folders: Vec<PathBuf> = opts.paths.iter().filter(|p| p.is_dir()).cloned().collect();
        let diag =
            collect_status_diagnostics(&app_paths, resolved.portable_root.is_some(), &folders);
        println!("{}", format_status_report(&diag));
        return ExitCode::SUCCESS;
    }

    if let Some(ref web) = opts.serve_web {
        return run_serve_web(web, &app_paths);
    }

    if opts.has_extension_management_flags() {
        return run_extension_cli(&opts, &app_paths);
    }

    if opts.import_vscode {
        return run_import_vscode(&opts, &app_paths);
    }

    let _stdin_guard = if opts.read_stdin {
        let tmp_dir = app_paths.user_data_dir.join("tmp");
        match capture_stdin_to_temp_file(std::io::stdin().lock(), &tmp_dir, MAX_STDIN_CAPTURE_BYTES)
        {
            Ok((path, capture)) => {
                if capture.truncated {
                    eprintln!(
                        "Warning: stdin exceeded {} bytes and was truncated.",
                        MAX_STDIN_CAPTURE_BYTES
                    );
                }
                opts.paths.push(path.clone());
                opts.read_stdin = false;
                StdinTempFileGuard(Some(path))
            }
            Err(err) => {
                eprintln!("Failed to read stdin: {err}");
                return ExitCode::from(1);
            }
        }
    } else {
        StdinTempFileGuard(None)
    };

    match opts.startup_mode(cfg!(feature = "desktop")) {
        StartupMode::Headless => run_headless(&opts),
        StartupMode::Desktop => {
            #[cfg(feature = "desktop")]
            {
                if let Err(err) = rustcode_app::desktop::run_desktop_app(opts) {
                    eprintln!("Desktop error: {err}");
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
            #[cfg(not(feature = "desktop"))]
            {
                run_headless(&opts)
            }
        }
    }
}

/// A GUI-subsystem build starts without a console. When it was started from a terminal and its
/// output is not redirected, borrow that terminal so `--help`, `--version` and `--status` still
/// print there.
#[cfg(all(windows, not(debug_assertions), feature = "desktop"))]
fn attach_parent_console() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };
    // SAFETY: both calls take plain values and have no memory-safety preconditions; when there
    // is no parent console AttachConsole fails and the process simply stays without one.
    unsafe {
        let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
        if stdout.is_null() || stdout == INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn main() -> ExitCode {
    #[cfg(all(windows, not(debug_assertions), feature = "desktop"))]
    attach_parent_console();
    // A staged update relaunches the new binary in apply mode (see updater::spawn_apply_helper).
    if let Some(code) = rustcode_app::updater::run_apply_helper_if_requested() {
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    let action = match parse_env_args() {
        Ok(action) => action,
        Err(err) => {
            eprintln!("{err}\n\n{}", usage_text());
            return ExitCode::from(2);
        }
    };

    match action {
        CliAction::ShowHelp => {
            println!("{}", usage_text());
            ExitCode::SUCCESS
        }
        CliAction::ShowVersion => {
            println!("{}", version_text());
            ExitCode::SUCCESS
        }
        CliAction::Run(opts) => dispatch_run(opts),
    }
}
