//! RustCode application binary entry point.

use rustcode_app::cli::{parse_env_args, usage_text, version_text, CliAction, CliOptions, StartupMode};
use rustcode_app::runtime::bootstrap_app;
use rustcode_platform::render::MockRenderSurface;
use std::process::ExitCode;

fn run_headless(opts: &CliOptions) -> ExitCode {
    println!("=======================================================");
    println!(" RustCode (vscode-in-rust) — 100% Vibe Coded in Rust ");
    println!(" High-performance, lightweight VS Code rewrite        ");
    println!("=======================================================");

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

    app.runtime_loop.shutdown(&mut app.window);
    println!("Bootstrap completed successfully.");
    ExitCode::SUCCESS
}

/// `rustcode --import-vscode [--from SOURCE] [--dry-run]`.
fn run_import_vscode(opts: &CliOptions) -> ExitCode {
    use rustcode_app::migration::{
        discover_installs, flatten_setting_keys, import_from, install_extensions, select_install,
        HostEnv, ImportOptions, ImportTarget,
    };

    let installs = discover_installs(&HostEnv::from_process());
    let Some(install) = select_install(&installs, opts.import_from.as_deref()) else {
        match opts.import_from.as_deref() {
            Some(from) => eprintln!("No VS Code installation or User directory matches '{from}'."),
            None => eprintln!("No VS Code, VS Code Insiders or VSCodium user data was found."),
        }
        return ExitCode::from(1);
    };
    let app_paths = rustcode_platform::AppPaths::resolve(
        opts.user_data_dir.as_deref(),
        opts.extensions_dir.as_deref(),
    );
    let target = ImportTarget::from_app_paths(&app_paths);
    let defaults = rustcode_platform::configuration::ConfigurationService::new().get_all();
    let known = flatten_setting_keys(&defaults);
    let options = ImportOptions {
        dry_run: opts.dry_run,
        ..ImportOptions::default()
    };
    let report = import_from(&install, &target, options, &known);
    println!("{}", report.summary());

    if !opts.dry_run && !opts.disable_extensions && !report.extensions.is_empty() {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(err) => {
                eprintln!("Cannot start the extension installer: {err}");
                return ExitCode::from(1);
            }
        };
        let client = std::sync::Arc::new(rustcode_ext_host::marketplace::MarketplaceClient::new(
            "https://open-vsx.org/api",
            std::sync::Arc::new(rustcode_ext_host::marketplace::CurlHttpTransport::new()),
        ));
        let installer =
            rustcode_ext_host::marketplace::ExtensionInstaller::new(client, &app_paths.extensions_dir);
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

fn main() -> ExitCode {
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
        CliAction::Run(opts) if opts.import_vscode => run_import_vscode(&opts),
        CliAction::Run(opts) => match opts.startup_mode(cfg!(feature = "desktop")) {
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
        },
    }
}
