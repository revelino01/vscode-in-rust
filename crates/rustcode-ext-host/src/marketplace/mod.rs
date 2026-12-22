//! Open VSX Marketplace Client & Extension Downloader.

pub mod bisect;
pub mod catalog;
pub mod client;
pub mod downloader;
pub mod icons;
pub mod installer;
pub mod marketplace_query;
pub mod recommendations;
pub mod signature;
pub mod transport;
pub mod types;
pub mod updater;

pub use bisect::{
    BisectFinishReason, BisectResponse, BisectState, BisectStepInfo, ExtensionBisectSession,
};
pub use catalog::{
    curated_catalog, filter_and_sort_metadata, map_file_extension_to_recommendations,
    search_curated_catalog, search_curated_catalog_page, validate_curated_entry,
};
pub use client::{
    resolve_marketplace_url, resolve_marketplace_url_from_config, MarketplaceClient,
    DEFAULT_OPEN_VSX_API_URL,
};
pub use downloader::ExtensionDownloader;
pub use icons::{
    detect_and_validate_icon, CachedIcon, ExtensionIconCache, IconFormat, ICON_MAX_BYTES,
};
pub use installer::{
    ExtensionInstaller, InstalledExtensionMeta, WorkspaceEnablementRecord, MAX_PACK_EXTENSIONS,
};
pub use marketplace_query::{
    cmp_semver_versions, compare_semver, parse_marketplace_query, parse_semver,
    satisfies_semver_range, select_target_version, MarketplaceQuery,
};
pub use recommendations::{
    compute_recommendations, discover_workspace_file_extensions, ExtensionRecommendation,
    RecommendationSource, WorkspaceExtensionsRecommendations,
};
pub use signature::{
    compute_sha256_hex, sign_vsix_ed25519, sign_vsix_sigzip, verify_vsix_signature,
    PublisherKeyring, SignatureVerificationPolicy, SignatureVerificationResult,
    TrustedPublisherKey, VsixSignatureEnvelope,
};
pub use transport::{
    validate_http_url, CurlHttpTransport, HttpClientConfig, HttpProxySupport, HttpResponse,
    HttpTransport, MarketplaceHttpClient, MockHttpClient, MockHttpTransport, ReqwestHttpClient,
};
pub use types::{
    current_target_platform, ExtensionEnablementState, ExtensionFiles, ExtensionMetadata,
    MarketplaceError, MarketplacePage, PackInstallProgress, PackInstallStage, SearchResponse,
};
pub use updater::{
    is_newer_version, select_rollback_version, ExtensionAutoUpdater, ExtensionUpdateAvailable,
    ExtensionUpdateScheduler, SemverVersion, UpdateNotification, UpdateRunReport,
    UpdateSchedulerCancelHandle, UpdateSchedulerConfig,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::LoadedExtension;
    use rustcode_platform::commands::CommandRegistry;
    use rustcode_platform::theme::ThemeService;
    use serde_json::json;
    use std::io::Write;
    use std::sync::Arc;
    use zip::write::SimpleFileOptions;

    fn create_test_vsix(manifest_json: &str, theme_json: Option<&str>) -> Vec<u8> {
        let mut buffer = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buffer);
            let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

            zip.start_file("extension/package.json", options).unwrap();
            zip.write_all(manifest_json.as_bytes()).unwrap();

            if let Some(t_json) = theme_json {
                zip.start_file("extension/themes/test-theme.json", options).unwrap();
                zip.write_all(t_json.as_bytes()).unwrap();
            }

            zip.start_file("extension/syntaxes/test.tmGrammar.json", options).unwrap();
            zip.write_all(b"{\"scopeName\": \"source.test\"}").unwrap();

            zip.finish().unwrap();
        }
        buffer.into_inner()
    }

    #[tokio::test]
    async fn test_open_vsx_marketplace_search_and_metadata() {
        let transport = Arc::new(MockHttpTransport::new());
        let client = MarketplaceClient::new("https://open-vsx.org/api", transport.clone());

        // Mock search response
        transport.set_response(
            "https://open-vsx.org/api/-/search?query=rust-analyzer&size=10&offset=0",
            serde_json::to_vec(&json!({
                "totalSize": 1,
                "extensions": [
                    {
                        "namespace": "rust-lang",
                        "name": "rust-analyzer",
                        "version": "0.3.1800",
                        "displayName": "rust-analyzer",
                        "description": "Rust language support",
                        "downloadUrl": "https://open-vsx.org/api/rust-lang/rust-analyzer/0.3.1800/file/rust-analyzer.vsix"
                    }
                ]
            })).unwrap(),
        );

        let search_res = client.search("rust-analyzer", Some(10), Some(0)).await.unwrap();
        assert_eq!(search_res.total_size, 1);
        assert_eq!(search_res.extensions.len(), 1);
        assert_eq!(search_res.extensions[0].name, "rust-analyzer");
        assert_eq!(
            search_res.extensions[0].resolved_download_url().as_deref(),
            Some("https://open-vsx.org/api/rust-lang/rust-analyzer/0.3.1800/file/rust-analyzer.vsix")
        );

        // Mock extension version metadata
        transport.set_response(
            "https://open-vsx.org/api/rust-lang/rust-analyzer/0.3.1800",
            serde_json::to_vec(&json!({
                "namespace": "rust-lang",
                "name": "rust-analyzer",
                "version": "0.3.1800",
                "displayName": "rust-analyzer",
                "files": {
                    "download": "https://open-vsx.org/api/rust-lang/rust-analyzer/0.3.1800/file/rust-analyzer.vsix"
                }
            })).unwrap(),
        );

        let meta = client.get_version_metadata("rust-lang", "rust-analyzer", "0.3.1800").await.unwrap();
        assert_eq!(meta.version, "0.3.1800");
        assert_eq!(
            meta.resolved_download_url().as_deref(),
            Some("https://open-vsx.org/api/rust-lang/rust-analyzer/0.3.1800/file/rust-analyzer.vsix")
        );
    }

    #[test]
    fn test_vsix_unpack_and_manifest_parsing() {
        let manifest_json = r#"{
            "name": "my-theme-pack",
            "publisher": "designer",
            "version": "1.2.0",
            "displayName": "My Theme Pack",
            "contributes": {
                "themes": [
                    {
                        "label": "Neon Dark",
                        "uiTheme": "vs-dark",
                        "path": "./themes/test-theme.json"
                    }
                ]
            }
        }"#;

        let theme_json = r##"{
            "name": "Neon Dark",
            "type": "dark",
            "colors": {
                "editor.background": "#001122"
            }
        }"##;

        let vsix_bytes = create_test_vsix(manifest_json, Some(theme_json));

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("rustcode_vsix_test_{}", now));
        let manifest = ExtensionDownloader::unpack_vsix(&vsix_bytes, &temp_dir).unwrap();

        assert_eq!(manifest.name, "my-theme-pack");
        assert_eq!(manifest.publisher, "designer");
        assert_eq!(manifest.version, "1.2.0");

        assert!(temp_dir.join("package.json").exists());
        assert!(temp_dir.join("themes/test-theme.json").exists());
        assert!(temp_dir.join("syntaxes/test.tmGrammar.json").exists());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_extension_installer_and_runtime_registration() {
        let manifest_json = r#"{
            "name": "super-tool",
            "publisher": "devteam",
            "version": "2.0.0",
            "displayName": "Super Tool",
            "contributes": {
                "commands": [
                    {
                        "command": "superTool.run",
                        "title": "Run Super Tool",
                        "category": "Tools"
                    }
                ],
                "themes": [
                    {
                        "label": "Super Dark",
                        "uiTheme": "vs-dark",
                        "path": "./themes/test-theme.json"
                    }
                ],
                "grammars": [
                    {
                        "language": "superlang",
                        "scopeName": "source.super",
                        "path": "./syntaxes/test.tmGrammar.json"
                    }
                ]
            }
        }"#;

        let theme_json = r##"{
            "name": "Super Dark",
            "type": "dark",
            "colors": {
                "editor.background": "#101010"
            }
        }"##;

        let vsix_bytes = create_test_vsix(manifest_json, Some(theme_json));

        let transport = Arc::new(MockHttpTransport::new());
        let dl_url = "https://open-vsx.org/api/devteam/super-tool/2.0.0/file/super-tool-2.0.0.vsix";

        transport.set_response(
            "https://open-vsx.org/api/devteam/super-tool",
            serde_json::to_vec(&json!({
                "namespace": "devteam",
                "name": "super-tool",
                "version": "2.0.0",
                "downloadUrl": dl_url
            })).unwrap(),
        );
        transport.set_response(dl_url, vsix_bytes);

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_ext_dir = std::env::temp_dir().join(format!("rustcode_install_test_{}", now));
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = ExtensionInstaller::new(client, &temp_ext_dir);

        let installed: LoadedExtension = installer
            .install_from_marketplace("devteam", "super-tool", None)
            .await
            .unwrap();

        assert_eq!(installed.manifest.name, "super-tool");
        assert_eq!(installed.manifest.publisher, "devteam");

        // Test registering contributions into CommandRegistry, ThemeService, and grammar registrar
        let commands = CommandRegistry::new();
        let mut theme_service = ThemeService::new();
        let mut registered_grammar = None;

        let (count, _subs) = installer
            .register_contributions(
                &installed,
                &commands,
                Some(&mut theme_service),
                |lang, path| {
                    registered_grammar = Some((lang.to_string(), path.to_path_buf()));
                    Ok(())
                },
            )
            .unwrap();

        assert_eq!(count, 3, "Should have registered 1 command, 1 theme, and 1 grammar");

        // Verify command execution
        assert!(commands.has_command("superTool.run"));
        let cmd_res = commands.execute("superTool.run", None).unwrap();
        assert_eq!(cmd_res.get("command").and_then(|c| c.as_str()), Some("superTool.run"));

        // Verify theme application
        assert_eq!(theme_service.current().name, "Super Dark");
        assert_eq!(
            theme_service.current().colors.get("editor.background").map(|s| s.as_str()),
            Some("#101010")
        );

        // Verify grammar registration
        assert!(registered_grammar.is_some());
        let (lang, path) = registered_grammar.unwrap();
        assert_eq!(lang, "superlang");
        assert!(path.ends_with("test.tmGrammar.json"));

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    fn unique_temp_dir(prefix: &str) -> std::path::PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), now))
    }

    #[tokio::test]
    async fn test_list_installed_and_folder_layouts() {
        let temp_ext_dir = unique_temp_dir("rustcode_list_installed");
        let transport = Arc::new(MockHttpTransport::new());

        let vsix_a = create_test_vsix(
            r#"{"name":"ext-a","publisher":"pubone","version":"1.0.0","displayName":"Ext A"}"#,
            None,
        );
        let vsix_b = create_test_vsix(
            r#"{"name":"ext-b","publisher":"pubtwo","version":"2.1.0","displayName":"Ext B"}"#,
            None,
        );

        let dl_url_a = "https://open-vsx.org/api/pubone/ext-a/1.0.0/file/ext-a.vsix";
        transport.set_response(
            "https://open-vsx.org/api/pubone/ext-a",
            serde_json::to_vec(&json!({
                "namespace": "pubone",
                "name": "ext-a",
                "version": "1.0.0",
                "downloadUrl": dl_url_a
            }))
            .unwrap(),
        );
        transport.set_response(dl_url_a, vsix_a);

        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = ExtensionInstaller::new(client, &temp_ext_dir);

        installer
            .install_from_marketplace("pubone", "ext-a", None)
            .await
            .unwrap();
        installer
            .install_from_vsix(&vsix_b, Some("pubtwo.ext-b"))
            .unwrap();

        // Write a non-extension file (e.g. .disabled.json) to ensure list_installed ignores files
        std::fs::write(temp_ext_dir.join(".disabled.json"), "[]").unwrap();

        let installed = installer.list_installed();
        assert_eq!(installed.len(), 2);
        assert_eq!(installed[0].manifest.publisher, "pubone");
        assert_eq!(installed[0].manifest.name, "ext-a");
        assert_eq!(installed[1].manifest.publisher, "pubtwo");
        assert_eq!(installed[1].manifest.name, "ext-b");

        // Verify LoadedExtension implements Debug + Clone
        let cloned = installed[0].clone();
        assert_eq!(cloned.manifest.name, "ext-a");
        assert!(!format!("{:?}", cloned).is_empty());

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    #[test]
    fn test_disabled_persistence_roundtrip() {
        let temp_ext_dir = unique_temp_dir("rustcode_disabled_roundtrip");
        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = ExtensionInstaller::new(client.clone(), &temp_ext_dir);

        // Read-only when absent
        assert!(installer.is_enabled("pubone.ext-a"));
        assert!(installer.load_disabled_set().is_empty());
        assert!(!temp_ext_dir.exists());

        // Disable persists .disabled.json
        installer.set_enabled("pubone.ext-a", false).unwrap();
        assert!(temp_ext_dir.join(".disabled.json").exists());
        assert!(!installer.is_enabled("pubone.ext-a"));
        assert!(!installer.is_enabled("PubOne.Ext-A")); // case-insensitive
        assert!(installer.load_disabled_set().contains("pubone.ext-a"));

        // Re-create installer pointing to same temp_dir to verify disk persistence
        let installer2 = ExtensionInstaller::new(client, &temp_ext_dir);
        assert!(!installer2.is_enabled("pubone.ext-a"));

        // Re-enable removes it
        installer2.set_enabled("PubOne.Ext-A", true).unwrap();
        assert!(installer2.is_enabled("pubone.ext-a"));
        assert!(installer2.load_disabled_set().is_empty());

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    #[test]
    fn test_uninstall_cleans_folders_and_disabled_state() {
        let temp_ext_dir = unique_temp_dir("rustcode_uninstall");
        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = ExtensionInstaller::new(client, &temp_ext_dir);

        let vsix_foo = create_test_vsix(
            r#"{"name":"foo","publisher":"pub","version":"1.0.0"}"#,
            None,
        );
        let vsix_foobar = create_test_vsix(
            r#"{"name":"foobar","publisher":"pub","version":"1.0.0"}"#,
            None,
        );

        installer.install_from_vsix(&vsix_foo, None).unwrap();
        installer.install_from_vsix(&vsix_foobar, None).unwrap();
        installer.set_enabled("pub.foo", false).unwrap();
        assert!(!installer.is_enabled("pub.foo"));

        assert!(installer.uninstall("pub", "foo").unwrap());
        assert!(!temp_ext_dir.join("pub.foo-1.0.0").exists());
        // Prefix sibling must remain untouched
        assert!(temp_ext_dir.join("pub.foobar-1.0.0").exists());
        // Disabled entry cleaned on uninstall
        assert!(installer.is_enabled("pub.foo"));
        // Uninstalling again returns Ok(false)
        assert!(!installer.uninstall("pub", "foo").unwrap());

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    #[test]
    fn test_path_traversal_rejected() {
        let temp_ext_dir = unique_temp_dir("rustcode_traversal");
        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = ExtensionInstaller::new(client, &temp_ext_dir);

        let benign_vsix = create_test_vsix(
            r#"{"name":"good","publisher":"pub","version":"1.0.0"}"#,
            None,
        );
        assert!(matches!(
            installer.install_from_vsix(&benign_vsix, Some("../escape")),
            Err(MarketplaceError::InvalidManifest(_))
        ));
        assert!(matches!(
            installer.install_from_vsix(&benign_vsix, Some("sub/dir")),
            Err(MarketplaceError::InvalidManifest(_))
        ));

        let evil_vsix = create_test_vsix(
            r#"{"name":"evil","publisher":"../../outside","version":"1.0.0"}"#,
            None,
        );
        assert!(matches!(
            installer.install_from_vsix(&evil_vsix, None),
            Err(MarketplaceError::InvalidManifest(_))
        ));

        assert!(matches!(
            installer.uninstall("../etc", "passwd"),
            Err(MarketplaceError::InvalidManifest(_))
        ));
        assert!(matches!(
            installer.uninstall("pub", "../evil"),
            Err(MarketplaceError::InvalidManifest(_))
        ));

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    #[test]
    fn test_curated_catalog_search() {
        let all = curated_catalog();
        assert!(!all.is_empty());

        let empty_q = search_curated_catalog("");
        assert_eq!(empty_q.total_size, all.len());

        let rust_q = search_curated_catalog("rust");
        assert!(rust_q
            .extensions
            .iter()
            .any(|e| e.namespace == "rust-lang" && e.name == "rust-analyzer"));
        assert_eq!(rust_q.total_size, rust_q.extensions.len());
    }

    #[test]
    fn test_register_contributions_rejects_path_escape() {
        let temp_root = unique_temp_dir("rustcode_contrib_escape");
        let ext_dir = temp_root.join("extensions");
        let outside_secret = temp_root.join("secret_grammar.json");
        let outside_theme = temp_root.join("secret_theme.json");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(&outside_secret, r#"{"scopeName": "source.secret"}"#).unwrap();
        std::fs::write(&outside_theme, r#"{"name": "Secret", "type": "dark", "colors": {}}"#).unwrap();

        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = ExtensionInstaller::new(client, &ext_dir);

        let commands = CommandRegistry::new();
        let mut theme_service = ThemeService::new();

        // Grammar path traversal via ./../../
        let vsix_grammar_escape = create_test_vsix(
            r#"{
                "name": "grammar-escape",
                "publisher": "pub",
                "version": "1.0.0",
                "contributes": {
                    "grammars": [{"language": "evil", "scopeName": "source.evil", "path": "./../../secret_grammar.json"}]
                }
            }"#,
            None,
        );
        let ext_g = installer.install_from_vsix(&vsix_grammar_escape, None).unwrap();
        let mut called = false;
        let res_g = installer.register_contributions(&ext_g, &commands, Some(&mut theme_service), |_, _| {
            called = true;
            Ok(())
        });
        assert!(matches!(res_g, Err(MarketplaceError::InvalidManifest(_))));
        assert!(!called);

        // Theme path traversal via ./../../
        let vsix_theme_escape = create_test_vsix(
            r#"{
                "name": "theme-escape",
                "publisher": "pub",
                "version": "1.0.0",
                "contributes": {
                    "themes": [{"label": "Evil", "uiTheme": "vs-dark", "path": "./../../secret_theme.json"}]
                }
            }"#,
            None,
        );
        let ext_t = installer.install_from_vsix(&vsix_theme_escape, None).unwrap();
        let res_t = installer.register_contributions(&ext_t, &commands, Some(&mut theme_service), |_, _| Ok(()));
        assert!(matches!(res_t, Err(MarketplaceError::InvalidManifest(_))));

        // Absolute, backslash, nul-byte, and curdir-only paths rejected
        for bad_path in ["/etc/passwd", "sub\\..\\..\\secret.json", "foo\0bar.json", ".", "./"] {
            let mut bad_ext = ext_g.clone();
            bad_ext.manifest.contributes.as_mut().unwrap().grammars.as_mut().unwrap()[0].path =
                bad_path.to_string();
            assert!(
                matches!(
                    installer.register_contributions(&bad_ext, &commands, None, |_, _| Ok(())),
                    Err(MarketplaceError::InvalidManifest(_))
                ),
                "expected InvalidManifest for path {}",
                bad_path
            );
        }

        // Symlink inside ext root pointing outside is rejected
        #[cfg(unix)]
        {
            let link_path = ext_g.root_dir.join("linked_grammar.json");
            std::os::unix::fs::symlink(&outside_secret, &link_path).unwrap();
            let mut sym_ext = ext_g.clone();
            sym_ext.manifest.contributes.as_mut().unwrap().grammars.as_mut().unwrap()[0].path =
                "./linked_grammar.json".to_string();
            let mut sym_called = false;
            let res_sym = installer.register_contributions(&sym_ext, &commands, None, |_, _| {
                sym_called = true;
                Ok(())
            });
            assert!(matches!(res_sym, Err(MarketplaceError::InvalidManifest(_))));
            assert!(!sym_called);
        }

        // Windows NTFS directory junction inside ext root pointing outside is also rejected
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let junction_dir = ext_g.root_dir.join("linked_dir");
            let cmd_line = format!(
                "\"mklink /J \"{}\" \"{}\"\"",
                junction_dir.display(),
                temp_root.display()
            );
            let status = std::process::Command::new("cmd.exe")
                .args(["/D", "/S", "/C"])
                .raw_arg(&cmd_line)
                .status()
                .expect("failed to execute mklink /J");
            assert!(status.success(), "mklink /J failed with {:?}", status);

            for escape_rel in ["./linked_dir/secret_grammar.json", "./linked_dir/nonexistent.json"] {
                let mut junc_ext = ext_g.clone();
                junc_ext.manifest.contributes.as_mut().unwrap().grammars.as_mut().unwrap()[0].path =
                    escape_rel.to_string();
                let mut junc_called = false;
                let res_junc = installer.register_contributions(&junc_ext, &commands, None, |_, _| {
                    junc_called = true;
                    Ok(())
                });
                assert!(
                    matches!(res_junc, Err(MarketplaceError::InvalidManifest(_))),
                    "expected InvalidManifest for junction escape path {}",
                    escape_rel
                );
                assert!(!junc_called);
            }
            let _ = std::fs::remove_dir(&junction_dir);
        }

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn test_uninstall_hyphen_prefix_and_corrupt_manifest_fallback() {
        let temp_ext_dir = unique_temp_dir("rustcode_uninstall_hyphen");
        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = ExtensionInstaller::new(client, &temp_ext_dir);

        // 1. Damaged sibling without package.json: pub.foo-bar-1.0.0 must NOT be deleted by uninstall("pub", "foo")
        let foo_dir = temp_ext_dir.join("pub.foo-1.0.0");
        let foo_bar_dir = temp_ext_dir.join("pub.foo-bar-1.0.0");
        std::fs::create_dir_all(&foo_dir).unwrap();
        std::fs::create_dir_all(&foo_bar_dir).unwrap();
        std::fs::write(
            foo_dir.join("package.json"),
            r#"{"name":"foo","publisher":"pub","version":"1.0.0"}"#,
        )
        .unwrap();

        assert!(installer.uninstall("pub", "foo").unwrap());
        assert!(!foo_dir.exists());
        assert!(foo_bar_dir.exists(), "pub.foo-bar-1.0.0 without package.json must remain intact");

        // 2. Corrupt package.json in pub.foo-1.0.0 and pub.foo-bar-1.0.0 falls back to folder-name match
        std::fs::create_dir_all(&foo_dir).unwrap();
        std::fs::write(foo_dir.join("package.json"), "{corrupt json").unwrap();
        std::fs::write(foo_bar_dir.join("package.json"), "{corrupt json").unwrap();

        assert!(installer.uninstall("pub", "foo").unwrap());
        assert!(!foo_dir.exists(), "corrupt pub.foo-1.0.0 should uninstall via folder fallback");
        assert!(foo_bar_dir.exists(), "corrupt pub.foo-bar-1.0.0 must remain intact");

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    #[test]
    fn test_install_rejects_reserved_dotfiles() {
        let temp_ext_dir = unique_temp_dir("rustcode_dotfiles");
        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = ExtensionInstaller::new(client, &temp_ext_dir);

        let benign_vsix = create_test_vsix(
            r#"{"name":"good","publisher":"pub","version":"1.0.0"}"#,
            None,
        );
        assert!(matches!(
            installer.install_from_vsix(&benign_vsix, Some(".disabled.json")),
            Err(MarketplaceError::InvalidManifest(_))
        ));
        assert!(matches!(
            installer.install_from_vsix(&benign_vsix, Some(".hidden")),
            Err(MarketplaceError::InvalidManifest(_))
        ));
        assert!(!temp_ext_dir.join(".disabled.json").is_dir());

        let dot_manifest_vsix = create_test_vsix(
            r#"{"name":".disabled.json","publisher":"","version":""}"#,
            None,
        );
        assert!(matches!(
            installer.install_from_vsix(&dot_manifest_vsix, None),
            Err(MarketplaceError::InvalidManifest(_))
        ));

        installer.set_enabled("pub.good", false).unwrap();
        assert!(!installer.is_enabled("pub.good"));

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    #[test]
    fn test_uninstall_by_id_dotted_name_and_publisher() {
        let temp_ext_dir = unique_temp_dir("rustcode_dotted_uninstall");
        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = ExtensionInstaller::new(client, &temp_ext_dir);

        let vsix_dotted_name = create_test_vsix(
            r#"{"name":"my.ext","publisher":"","version":"1.0.0"}"#,
            None,
        );
        let vsix_dotted_pub = create_test_vsix(
            r#"{"name":"ext","publisher":"pub.org","version":"1.0.0"}"#,
            None,
        );

        installer.install_from_vsix(&vsix_dotted_name, None).unwrap();
        installer.install_from_vsix(&vsix_dotted_pub, None).unwrap();
        assert_eq!(installer.list_installed().len(), 2);

        assert!(installer.uninstall_by_id("my.ext").unwrap());
        assert!(installer.uninstall_by_id("PUB.ORG.EXT").unwrap());
        assert!(installer.list_installed().is_empty());

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    #[test]
    fn test_disabled_whitespace_trimming_symmetry() {
        let temp_ext_dir = unique_temp_dir("rustcode_disabled_ws");
        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = ExtensionInstaller::new(client, &temp_ext_dir);

        installer.set_enabled(" pub.space ", false).unwrap();
        assert!(!installer.is_enabled(" pub.space "));
        assert!(!installer.is_enabled("pub.space"));

        installer.set_enabled("  pub.space  ", true).unwrap();
        assert!(installer.is_enabled(" pub.space "));
        assert!(installer.is_enabled("pub.space"));

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    #[test]
    fn test_install_rejects_symlink_target_dir() {
        let temp_root = unique_temp_dir("rustcode_symlink_target");
        let ext_dir = temp_root.join("extensions");
        let outside_dir = temp_root.join("outside_target");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_dir, ext_dir.join("pub.symtarget-1.0.0")).unwrap();
            let transport = Arc::new(MockHttpTransport::new());
            let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
            let installer = ExtensionInstaller::new(client, &ext_dir);

            let vsix = create_test_vsix(
                r#"{"name":"symtarget","publisher":"pub","version":"1.0.0"}"#,
                None,
            );
            let res = installer.install_from_vsix(&vsix, None);
            assert!(matches!(res, Err(MarketplaceError::InvalidManifest(_))));
            assert!(!outside_dir.join("package.json").exists());
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let junction = ext_dir.join("pub.symtarget-1.0.0");
            let cmd_line = format!(
                "\"mklink /J \"{}\" \"{}\"\"",
                junction.display(),
                outside_dir.display()
            );
            let status = std::process::Command::new("cmd.exe")
                .args(["/D", "/S", "/C"])
                .raw_arg(&cmd_line)
                .status()
                .expect("failed to execute mklink /J");
            assert!(status.success(), "mklink /J failed with {:?}", status);

            let transport = Arc::new(MockHttpTransport::new());
            let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
            let installer = ExtensionInstaller::new(client, &ext_dir);

            let vsix = create_test_vsix(
                r#"{"name":"symtarget","publisher":"pub","version":"1.0.0"}"#,
                None,
            );
            let res = installer.install_from_vsix(&vsix, None);
            assert!(matches!(res, Err(MarketplaceError::InvalidManifest(_))));
            assert!(!outside_dir.join("package.json").exists());
            let _ = std::fs::remove_dir(&junction);
        }

        // Verify default_extensions_dir resolves to an absolute path when HOME or USERPROFILE is set
        if std::env::var_os("HOME").is_some() || std::env::var_os("USERPROFILE").is_some() {
            let def_dir = ExtensionDownloader::default_extensions_dir();
            assert!(def_dir.is_absolute(), "expected absolute default extensions dir, got {:?}", def_dir);
            assert!(def_dir.ends_with(std::path::Path::new(".rustcode").join("extensions")));
        }

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn test_vsix_zip_slip_ads_symlink_and_zip_bomb_rejected() {
        use super::downloader::{sha256_hex, VsixUnpackLimits};

        // 1. Verify SHA-256 against known NIST vectors ("", "abc")
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let build_malicious_zip = |bad_entry: Option<&str>, symlink: bool, big_zeros: Option<usize>| -> Vec<u8> {
            let mut buffer = std::io::Cursor::new(Vec::new());
            {
                let mut zip = zip::ZipWriter::new(&mut buffer);
                let stored =
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
                zip.start_file("extension/package.json", stored).unwrap();
                zip.write_all(br#"{"name":"bad","publisher":"evil","version":"1.0.0"}"#)
                    .unwrap();

                if let Some(entry) = bad_entry {
                    zip.start_file(entry, stored).unwrap();
                    zip.write_all(b"pwn").unwrap();
                }
                if symlink {
                    zip.add_symlink("extension/link.txt", "../../etc/passwd", stored)
                        .unwrap();
                }
                if let Some(size) = big_zeros {
                    let deflated = SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated);
                    zip.start_file("extension/bomb.bin", deflated).unwrap();
                    zip.write_all(&vec![0u8; size]).unwrap();
                }
                zip.finish().unwrap();
            }
            buffer.into_inner()
        };

        let temp_root = unique_temp_dir("rustcode_vsix_security");
        let opts = [
            "../escape.txt",
            "extension/../../escape.txt",
            "/etc/passwd",
            r"extension\backslash.txt",
            "C:drive.txt",
            "C:/abs.txt",
            "extension/file.txt:ads:$DATA",
        ];
        for entry in opts {
            let vsix = build_malicious_zip(Some(entry), false, None);
            let out = temp_root.join("out_bad");
            let res = ExtensionDownloader::unpack_vsix(&vsix, &out);
            assert!(
                matches!(res, Err(MarketplaceError::Archive(_))),
                "expected Archive error for {}",
                entry
            );
            assert!(!out.exists(), "failed unpack must not create target dir for {}", entry);
        }

        // Symlink entry inside VSIX rejected
        let sym_vsix = build_malicious_zip(None, true, None);
        let out_sym = temp_root.join("out_sym");
        assert!(matches!(
            ExtensionDownloader::unpack_vsix(&sym_vsix, &out_sym),
            Err(MarketplaceError::Archive(_))
        ));
        assert!(!out_sym.exists());

        // Zip bomb rejected by compression ratio limit (512 KiB of zeros deflated < 1 KiB -> >500x ratio)
        let bomb_vsix = build_malicious_zip(None, false, Some(512 * 1024));
        let out_bomb = temp_root.join("out_bomb");
        assert!(matches!(
            ExtensionDownloader::unpack_vsix(&bomb_vsix, &out_bomb),
            Err(MarketplaceError::Archive(_))
        ));
        assert!(!out_bomb.exists());

        // Tight total-byte and max-entry limits rejected cleanly
        let benign = create_test_vsix(
            r#"{"name":"ok","publisher":"pub","version":"1.0.0"}"#,
            None,
        );
        let out_tight = temp_root.join("out_tight");
        assert!(matches!(
            ExtensionDownloader::unpack_vsix_with_limits(
                &benign,
                &out_tight,
                VsixUnpackLimits {
                    max_entries: 1,
                    ..Default::default()
                }
            ),
            Err(MarketplaceError::Archive(_))
        ));
        assert!(matches!(
            ExtensionDownloader::unpack_vsix_with_limits(
                &benign,
                &out_tight,
                VsixUnpackLimits {
                    max_total_uncompressed_bytes: 10,
                    ..Default::default()
                }
            ),
            Err(MarketplaceError::Archive(_))
        ));
        assert!(!out_tight.exists());

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn test_vsix_unix_mode_sanitization_and_executable_preservation() {
        use super::downloader::sanitize_vsix_unix_mode;

        assert_eq!(sanitize_vsix_unix_mode(0), None);
        assert_eq!(sanitize_vsix_unix_mode(0o100_000), None);
        assert_eq!(sanitize_vsix_unix_mode(0o100_755), Some(0o755));
        assert_eq!(sanitize_vsix_unix_mode(0o755), Some(0o755));
        assert_eq!(sanitize_vsix_unix_mode(0o100_700), Some(0o700));
        assert_eq!(sanitize_vsix_unix_mode(0o100_644), Some(0o644));
        assert_eq!(sanitize_vsix_unix_mode(0o100_600), Some(0o600));
        // Strip SUID/SGID/sticky and group/world write bits; guarantee owner rw.
        assert_eq!(sanitize_vsix_unix_mode(0o104_755), Some(0o755));
        assert_eq!(sanitize_vsix_unix_mode(0o102_755), Some(0o755));
        assert_eq!(sanitize_vsix_unix_mode(0o101_777), Some(0o755));
        assert_eq!(sanitize_vsix_unix_mode(0o100_555), Some(0o755));
        assert_eq!(sanitize_vsix_unix_mode(0o100_444), Some(0o644));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mut buffer = std::io::Cursor::new(Vec::new());
            {
                let mut zip = zip::ZipWriter::new(&mut buffer);
                let data_opts = SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored)
                    .unix_permissions(0o644);
                let exec_opts = SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored)
                    .unix_permissions(0o4777);
                zip.start_file("extension/package.json", data_opts).unwrap();
                zip.write_all(br#"{"name":"native","publisher":"pub","version":"1.0.0"}"#)
                    .unwrap();
                zip.start_file("extension/server/helper", exec_opts)
                    .unwrap();
                zip.write_all(b"#!/bin/sh\nexit 0\n").unwrap();
                zip.finish().unwrap();
            }

            let tmp = tempfile::tempdir().unwrap();
            let out_dir = tmp.path().join("pub.native-1.0.0");
            ExtensionDownloader::unpack_vsix(&buffer.into_inner(), &out_dir).unwrap();

            let helper_mode = std::fs::metadata(out_dir.join("server/helper"))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777;
            assert_eq!(helper_mode, 0o755);

            let pkg_mode = std::fs::metadata(out_dir.join("package.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777;
            assert_eq!(pkg_mode, 0o644);
        }
    }

    #[tokio::test]
    async fn test_marketplace_sha256_verification_and_identifier_sanitisation() {
        use super::downloader::sha256_hex;

        let temp_ext_dir = unique_temp_dir("rustcode_vsix_sha256");
        let transport = Arc::new(MockHttpTransport::new());
        let dl_url = "https://open-vsx.org/api/pub/tool/1.0.0/file/tool.vsix";
        let vsix = create_test_vsix(
            r#"{"name":"tool","publisher":"pub","version":"1.0.0"}"#,
            None,
        );
        let good_sha = sha256_hex(&vsix);

        transport.set_response(
            "https://open-vsx.org/api/pub/tool",
            serde_json::to_vec(&json!({
                "namespace": "pub",
                "name": "tool",
                "version": "1.0.0",
                "files": {
                    "download": dl_url,
                    "sha256": good_sha
                }
            }))
            .unwrap(),
        );
        transport.set_response(dl_url, vsix.clone());

        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport.clone()));
        let installer = ExtensionInstaller::new(client, &temp_ext_dir);
        let installed = installer
            .install_from_marketplace("pub", "tool", None)
            .await
            .unwrap();
        assert_eq!(installed.manifest.name, "tool");

        // Wrong SHA-256 fails cleanly without modifying install dir
        assert!(matches!(
            installer.install_from_vsix_with_sha256(&vsix, Some(&"0".repeat(64)), None),
            Err(MarketplaceError::Archive(_))
        ));

        // Reserved OS device name and ADS in publisher/name rejected
        let ads_vsix = create_test_vsix(
            r#"{"name":"foo:bar","publisher":"pub","version":"1.0.0"}"#,
            None,
        );
        assert!(matches!(
            installer.install_from_vsix(&ads_vsix, None),
            Err(MarketplaceError::InvalidManifest(_))
        ));
        let con_vsix = create_test_vsix(
            r#"{"name":"good","publisher":"CON","version":"1.0.0"}"#,
            None,
        );
        assert!(matches!(
            installer.install_from_vsix(&con_vsix, None),
            Err(MarketplaceError::InvalidManifest(_))
        ));

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    #[tokio::test]
    async fn test_real_open_vsx_schema_sha256_url_search_options_and_upgrade_pruning() {
        use super::downloader::sha256_hex;

        let temp_ext_dir = unique_temp_dir("rustcode_vsix_real_schema");
        let transport = Arc::new(MockHttpTransport::new());

        let vsix_v1 = create_test_vsix(
            r#"{
                "name": "sample-ext",
                "publisher": "acme",
                "version": "1.0.0",
                "displayName": "Sample Ext",
                "contributes": {
                    "commands": [
                        {
                            "command": "sample.hello",
                            "title": { "value": "Say Hello", "original": "Say Hello" },
                            "category": { "value": "Sample", "original": "Sample" }
                        }
                    ],
                    "grammars": [
                        { "scopeName": "source.embedded", "path": "./syntaxes/test.tmGrammar.json" }
                    ],
                    "keybindings": [
                        { "command": "sample.hello" }
                    ]
                }
            }"#,
            None,
        );
        let vsix_v2 = create_test_vsix(
            r#"{
                "name": "sample-ext",
                "publisher": "acme",
                "version": "2.0.0",
                "displayName": "Sample Ext"
            }"#,
            None,
        );
        let sha_v1 = sha256_hex(&vsix_v1);
        let sha_v2 = sha256_hex(&vsix_v2);

        let dl_v1 = "https://open-vsx.org/api/acme/sample-ext/1.0.0/file/acme.sample-ext-1.0.0.vsix";
        let sha_url_v1 = "https://open-vsx.org/api/acme/sample-ext/1.0.0/file/acme.sample-ext-1.0.0.sha256";
        let man_url_v1 = "https://open-vsx.org/api/acme/sample-ext/1.0.0/file/package.json";
        let dl_v2 = "https://open-vsx.org/api/acme/sample-ext/2.0.0/file/acme.sample-ext-2.0.0.vsix";
        let sha_url_v2 = "https://open-vsx.org/api/acme/sample-ext/2.0.0/file/acme.sample-ext-2.0.0.sha256";

        transport.set_response(
            "https://open-vsx.org/api/-/search?query=sample&size=20&offset=0&category=Themes&sortBy=downloadCount&sortOrder=desc",
            serde_json::to_vec(&json!({
                "totalSize": 1,
                "extensions": [{
                    "namespace": "acme",
                    "namespaceDisplayName": "Acme Corp",
                    "name": "sample-ext",
                    "version": "1.0.0",
                    "displayName": "Sample Ext",
                    "description": "Real schema test",
                    "verified": true,
                    "downloadCount": 42000,
                    "averageRating": 4.8,
                    "reviewCount": 12,
                    "downloadSizes": { "universal": 123456 },
                    "bugs": "https://github.com/acme/sample/issues",
                    "files": {
                        "download": dl_v1,
                        "sha256": sha_url_v1,
                        "manifest": man_url_v1
                    }
                }]
            }))
            .unwrap(),
        );
        transport.set_response(
            "https://open-vsx.org/api/acme/sample-ext",
            serde_json::to_vec(&json!({
                "namespace": "acme",
                "namespaceDisplayName": "Acme Corp",
                "name": "sample-ext",
                "version": "1.0.0",
                "verified": true,
                "files": {
                    "download": dl_v1,
                    "sha256": sha_url_v1,
                    "manifest": man_url_v1
                }
            }))
            .unwrap(),
        );
        transport.set_response(dl_v1, vsix_v1);
        transport.set_response(sha_url_v1, format!("{}  acme.sample-ext-1.0.0.vsix\n", sha_v1).into_bytes());
        transport.set_response(
            man_url_v1,
            br#"{"name":"sample-ext","publisher":"acme","version":"1.0.0","contributes":{"commands":[{"command":"sample.hello","title":{"value":"Say Hello","original":"Say Hello"}}]}}"#.to_vec(),
        );

        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport.clone()));
        let search = client
            .search_with_options("sample", Some("Themes"), Some("downloadCount"), Some("desc"), Some(20), Some(0))
            .await
            .unwrap();
        assert_eq!(search.extensions.len(), 1);
        let meta = &search.extensions[0];
        assert!(meta.verified);
        assert_eq!(meta.publisher_display_name(), "Acme Corp");
        assert_eq!(meta.primary_download_size(), Some(123456));
        assert_eq!(meta.bugs.as_deref(), Some("https://github.com/acme/sample/issues"));

        // Fetch manifest remotely via files.manifest
        let remote_manifest = client.get_extension_manifest(meta).await.unwrap();
        assert_eq!(
            remote_manifest.contributes.unwrap().commands.unwrap()[0].title,
            "Say Hello"
        );

        // Stale requested version ("0.9.0") falls back to latest when 0.9.0 returns NotFound,
        // downloads the .sha256 URL, verifies SHA-256, and parses embedded grammar + LocalizedString
        let installer = ExtensionInstaller::new(client.clone(), &temp_ext_dir);
        let inst_v1 = installer
            .install_from_marketplace("acme", "sample-ext", Some("0.9.0"))
            .await
            .unwrap();
        assert_eq!(inst_v1.manifest.version, "1.0.0");
        assert_eq!(installer.list_installed().len(), 1);

        // Upgrading to 2.0.0 prunes the superseded 1.0.0 directory
        transport.set_response(
            "https://open-vsx.org/api/acme/sample-ext/2.0.0",
            serde_json::to_vec(&json!({
                "namespace": "acme",
                "name": "sample-ext",
                "version": "2.0.0",
                "files": { "download": dl_v2, "sha256": sha_url_v2 }
            }))
            .unwrap(),
        );
        transport.set_response(dl_v2, vsix_v2);
        transport.set_response(sha_url_v2, sha_v2.into_bytes());
        let inst_v2 = installer
            .install_from_marketplace("acme", "sample-ext", Some("2.0.0"))
            .await
            .unwrap();
        assert_eq!(inst_v2.manifest.version, "2.0.0");
        let installed = installer.list_installed();
        assert_eq!(installed.len(), 1, "superseded 1.0.0 folder should be pruned on upgrade");
        assert_eq!(installed[0].manifest.version, "2.0.0");

        // Mismatched .sha256 URL digest rejects cleanly
        transport.set_response(sha_url_v2, "0".repeat(64).into_bytes());
        assert!(matches!(
            installer.install_from_marketplace("acme", "sample-ext", Some("2.0.0")).await,
            Err(MarketplaceError::Archive(_))
        ));

        // resolve_marketplace_url respects explicit config
        assert_eq!(
            resolve_marketplace_url(Some("https://custom.registry/api/")),
            "https://custom.registry/api"
        );

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }

    #[tokio::test]
    async fn test_specific_version_rollback_pin_and_scheduled_updates() {
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockHttpClient::new());
        let base = "https://open-vsx.org/api";

        let v1_vsix = create_test_vsix(
            r#"{"name":"demo","publisher":"acme","version":"1.0.0"}"#,
            None,
        );
        let v2_vsix = create_test_vsix(
            r#"{"name":"demo","publisher":"acme","version":"2.0.0"}"#,
            None,
        );
        let v1_url = format!("{base}/acme/demo/1.0.0/file/acme.demo-1.0.0.vsix");
        let v2_url = format!("{base}/acme/demo/2.0.0/file/acme.demo-2.0.0.vsix");

        transport.set_response(
            format!("{base}/acme/demo"),
            serde_json::to_vec(&json!({
                "namespace": "acme",
                "name": "demo",
                "version": "2.0.0",
                "downloadUrl": v2_url,
                "allVersions": {
                    "latest": format!("{base}/acme/demo/2.0.0"),
                    "1.0.0": format!("{base}/acme/demo/1.0.0"),
                    "2.0.0": format!("{base}/acme/demo/2.0.0"),
                    "1.5.0-rc.1": format!("{base}/acme/demo/1.5.0-rc.1")
                }
            }))
            .unwrap(),
        );
        transport.set_response(
            format!("{base}/acme/demo/1.0.0"),
            serde_json::to_vec(&json!({
                "namespace": "acme",
                "name": "demo",
                "version": "1.0.0",
                "downloadUrl": v1_url
            }))
            .unwrap(),
        );
        transport.set_response(
            format!("{base}/acme/demo/2.0.0"),
            serde_json::to_vec(&json!({
                "namespace": "acme",
                "name": "demo",
                "version": "2.0.0",
                "downloadUrl": v2_url
            }))
            .unwrap(),
        );
        transport.set_response(&v1_url, v1_vsix);
        transport.set_response(&v2_url, v2_vsix);

        let client = Arc::new(MarketplaceClient::new(base, transport));
        let versions = client.list_extension_versions("acme", "demo").await.unwrap();
        assert_eq!(versions, vec!["2.0.0", "1.5.0-rc.1", "1.0.0"]);

        let installer = ExtensionInstaller::new(client, tmp.path());
        // Missing exact version fails cleanly without upgrading to latest
        assert!(installer
            .install_specific_version("acme", "demo", "9.9.9", true)
            .await
            .is_err());

        // Install v2.0.0, then roll back to v1.0.0 (skips 1.5.0-rc.1 prerelease per SemVer range `*`)
        installer
            .install_from_marketplace("acme", "demo", None)
            .await
            .unwrap();
        let rolled = installer
            .rollback_to_previous_version("acme", "demo")
            .await
            .unwrap();
        assert_eq!(rolled.manifest.version, "1.0.0");
        assert_eq!(
            installer.pinned_version("acme.demo").as_deref(),
            Some("1.0.0")
        );

        // Scheduled auto-updater skips pinned extension!
        let cfg = rustcode_platform::configuration::ConfigurationService::new();
        let mut scheduler = ExtensionUpdateScheduler::new(UpdateSchedulerConfig::default());
        let report = scheduler.tick(&installer, &cfg).await;
        assert_eq!(report.updates_found.len(), 1);
        assert!(report.updates_applied.is_empty());
        assert_eq!(report.skipped_pinned_ids, vec!["acme.demo"]);
        assert_eq!(installer.list_installed()[0].manifest.version, "1.0.0");

        // Unpinning allows scheduled update to upgrade cleanly to v2.0.0
        assert!(installer.unpin_version("acme.demo").unwrap());
        let report2 = scheduler.tick(&installer, &cfg).await;
        assert_eq!(report2.updates_applied.len(), 1);
        assert_eq!(installer.list_installed()[0].manifest.version, "2.0.0");
    }

    #[tokio::test]
    async fn test_open_vsx_registry_signed_install() {
        use ed25519_dalek::Signer as _;
        use std::io::Write as _;

        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockHttpClient::new());
        let base = "https://open-vsx.org/api";
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[0x22u8; 32]);
        let vsix = create_test_vsix(
            r#"{"name":"demo","publisher":"acme","version":"1.0.0"}"#,
            None,
        );

        // Open VSX layout: raw Ed25519 signature over the `.vsix` bytes.
        let mut sigzip = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut sigzip);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file(".signature.sig", opts).unwrap();
            zw.write_all(&signing_key.sign(&vsix).to_bytes()).unwrap();
            zw.finish().unwrap();
        }

        let mut der = vec![
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        der.extend_from_slice(&signing_key.verifying_key().to_bytes());
        let pem = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, der)
        );

        transport.set_response(
            format!("{base}/acme/demo"),
            serde_json::to_vec(&json!({
                "namespace": "acme",
                "name": "demo",
                "version": "1.0.0",
                "files": {
                    "download": format!("{base}/files/demo.vsix"),
                    "signature": format!("{base}/files/demo.sigzip"),
                    "publicKey": format!("{base}/-/public-key/k")
                }
            }))
            .unwrap(),
        );
        transport.set_response(format!("{base}/files/demo.vsix"), vsix.clone());
        transport.set_response(format!("{base}/files/demo.sigzip"), sigzip.into_inner());
        transport.set_response(format!("{base}/-/public-key/k"), pem);

        let client = Arc::new(MarketplaceClient::new(base, transport.clone()));
        let installer = ExtensionInstaller::new(client, tmp.path()).with_signature_verification(
            SignatureVerificationPolicy::Warn,
            Arc::new(PublisherKeyring::new()),
        );
        installer
            .install_from_marketplace("acme", "demo", None)
            .await
            .unwrap();

        let mut tampered = vsix.clone();
        tampered.push(0);
        transport.set_response(format!("{base}/files/demo.vsix"), tampered.clone());
        assert!(matches!(
            installer.install_from_marketplace("acme", "demo", None).await,
            Err(MarketplaceError::SignatureInvalid(_))
        ));

        // Hand-test bug C4: no publisher needs its own key. Even `strict` trusts the
        // registry key when the marketplace itself serves it, and still rejects tampering.
        let strict_dir = tempfile::tempdir().unwrap();
        let strict = ExtensionInstaller::new(
            Arc::new(MarketplaceClient::new(base, transport.clone())),
            strict_dir.path(),
        )
        .with_signature_verification(
            SignatureVerificationPolicy::Strict,
            Arc::new(PublisherKeyring::new()),
        );
        assert!(matches!(
            strict.install_from_marketplace("acme", "demo", None).await,
            Err(MarketplaceError::SignatureInvalid(_))
        ));
        transport.set_response(format!("{base}/files/demo.vsix"), vsix.clone());
        strict
            .install_from_marketplace("acme", "demo", None)
            .await
            .unwrap();

        // Metadata without a public key: `warn` installs like an unsigned package, `strict`
        // refuses.
        transport.set_response(
            format!("{base}/acme/demo"),
            serde_json::to_vec(&json!({
                "namespace": "acme",
                "name": "demo",
                "version": "1.0.0",
                "files": {
                    "download": format!("{base}/files/demo.vsix"),
                    "signature": format!("{base}/files/demo.sigzip")
                }
            }))
            .unwrap(),
        );
        let warn_dir = tempfile::tempdir().unwrap();
        let warn = ExtensionInstaller::new(
            Arc::new(MarketplaceClient::new(base, transport.clone())),
            warn_dir.path(),
        )
        .with_signature_verification(
            SignatureVerificationPolicy::Warn,
            Arc::new(PublisherKeyring::new()),
        );
        warn.install_from_marketplace("acme", "demo", None)
            .await
            .unwrap();
        let strict_dir2 = tempfile::tempdir().unwrap();
        let strict2 = ExtensionInstaller::new(
            Arc::new(MarketplaceClient::new(base, transport.clone())),
            strict_dir2.path(),
        )
        .with_signature_verification(
            SignatureVerificationPolicy::Strict,
            Arc::new(PublisherKeyring::new()),
        );
        assert!(strict2
            .install_from_marketplace("acme", "demo", None)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn test_workspace_enablement_pack_progress_bisect_and_signed_install() {
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockHttpClient::new());
        let base = "https://open-vsx.org/api";

        // Workspace-scoped enable/disable resolution
        let secret = [0x11u8; 32];
        let pk = ed25519_dalek::SigningKey::from_bytes(&secret)
            .verifying_key()
            .to_bytes();
        let mut keyring = PublisherKeyring::new();
        keyring.add_key(TrustedPublisherKey::from_raw_bytes("acme", "k1", &pk));

        let pack_vsix = create_test_vsix(
            r#"{"name":"pack","publisher":"acme","version":"1.0.0","extensionPack":["acme.dep"]}"#,
            None,
        );
        // Intentional cycle: dep -> pack
        let dep_vsix = create_test_vsix(
            r#"{"name":"dep","publisher":"acme","version":"1.0.0","extensionDependencies":["acme.pack"]}"#,
            None,
        );
        let pack_sig = sign_vsix_sigzip(&pack_vsix, "acme", "k1", &secret).unwrap();
        let dep_sig = sign_vsix_sigzip(&dep_vsix, "acme", "k1", &secret).unwrap();

        transport.set_response(
            format!("{base}/acme/pack"),
            serde_json::to_vec(&json!({
                "namespace": "acme",
                "name": "pack",
                "version": "1.0.0",
                "files": {
                    "download": format!("{base}/files/pack.vsix"),
                    "signature": format!("{base}/files/pack.sigzip")
                }
            }))
            .unwrap(),
        );
        transport.set_response(
            format!("{base}/acme/dep"),
            serde_json::to_vec(&json!({
                "namespace": "acme",
                "name": "dep",
                "version": "1.0.0",
                "files": {
                    "download": format!("{base}/files/dep.vsix"),
                    "signature": format!("{base}/files/dep.sigzip")
                }
            }))
            .unwrap(),
        );
        transport.set_response(format!("{base}/files/pack.vsix"), pack_vsix.clone());
        transport.set_response(format!("{base}/files/pack.sigzip"), pack_sig);
        transport.set_response(format!("{base}/files/dep.vsix"), dep_vsix);
        transport.set_response(format!("{base}/files/dep.sigzip"), dep_sig);

        let client = Arc::new(MarketplaceClient::new(base, transport.clone()));
        let installer = ExtensionInstaller::new(client.clone(), tmp.path())
            .with_signature_verification(SignatureVerificationPolicy::Strict, Arc::new(keyring));

        let mut stages = Vec::new();
        let installed = installer
            .install_with_pack_with_progress("acme", "pack", false, |p| stages.push(p))
            .await
            .unwrap();
        assert_eq!(installed.len(), 2);
        assert!(stages.iter().any(|p| p.stage == PackInstallStage::Completed));

        // Tampered VSIX rejected under Strict policy
        let mut bad_vsix = pack_vsix;
        bad_vsix[0] ^= 1;
        transport.set_response(format!("{base}/files/pack.vsix"), bad_vsix);
        assert!(matches!(
            installer.install_from_marketplace("acme", "pack", None).await,
            Err(MarketplaceError::SignatureInvalid(_))
        ));

        // Workspace enablement overrides global state per workspace
        installer.disable_for_workspace("acme.pack", "/ws/one").unwrap();
        assert_eq!(
            installer.enablement_state("acme.pack", Some("/ws/one")),
            ExtensionEnablementState::DisabledWorkspace
        );
        assert!(!installer.is_enabled_in_workspace("acme.pack", Some("/ws/one")));
        assert!(installer.is_enabled_in_workspace("acme.pack", Some("/ws/two")));

        installer.set_enabled("acme.dep", false).unwrap();
        installer.enable_for_workspace("acme.dep", "/ws/one").unwrap();
        assert!(installer.is_enabled_in_workspace("acme.dep", Some("/ws/one")));
        assert!(!installer.is_enabled_in_workspace("acme.dep", None));

        // Bisect persists & restores original disabled list on finish
        installer.set_enabled("acme.dep", true).unwrap();
        let session = installer.start_bisect_session().unwrap();
        assert!(session.is_running());
        assert!(installer.bisect_file_path().is_file());
        let stopped = installer.stop_bisect_session().unwrap().unwrap();
        assert_eq!(stopped.state, BisectState::Stopped);
        assert!(installer.is_enabled("acme.pack"));
        assert!(installer.is_enabled("acme.dep"));

        // Pagination cursor via search_query
        transport.set_response(
            format!("{base}/-/search?query=rust&size=1&offset=0&sortBy=downloadCount&sortOrder=desc"),
            serde_json::to_vec(&json!({
                "totalSize": 2,
                "extensions": [{"namespace": "rust-lang", "name": "rust-analyzer", "version": "0.3.2100"}]
            }))
            .unwrap(),
        );
        let page = client
            .search_query("@sort:installs rust", Some(1), Some(0))
            .await
            .unwrap();
        assert_eq!(page.total_size, 2);
        assert!(page.has_more);
        assert_eq!(page.next_offset(), 1);

        // Custom gallery URL from configuration
        let cfg = rustcode_platform::configuration::ConfigurationService::new();
        cfg.update(
            "extensions.gallery.serviceUrl",
            json!("https://internal.vsx.example/api/"),
            rustcode_platform::configuration::ConfigurationTarget::User,
        )
        .unwrap();
        assert_eq!(
            resolve_marketplace_url_from_config(&cfg),
            "https://internal.vsx.example/api"
        );
    }

    #[tokio::test]
    #[ignore = "hits live https://open-vsx.org/api; run manually with -- --ignored"]
    async fn test_live_open_vsx_search_readme_and_vsix_install() {
        let temp_ext_dir = unique_temp_dir("rustcode_live_openvsx");
        let client = Arc::new(MarketplaceClient::default_client());

        // 1. Live search
        let res = client.search("dracula", Some(5), Some(0)).await.unwrap();
        assert!(!res.extensions.is_empty(), "live Open VSX search returned 0 extensions");

        // 2. Live metadata + README
        let meta = client
            .get_extension_metadata("dracula-theme", "theme-dracula")
            .await
            .unwrap();
        assert_eq!(meta.id(), "dracula-theme.theme-dracula");
        let readme = client.get_extension_readme(&meta).await.unwrap();
        assert!(!readme.trim().is_empty());

        // 3. Live VSIX download + SHA-256 verification + unpack + manifest parse
        let installer = ExtensionInstaller::new(client, &temp_ext_dir);
        let loaded = installer
            .install_from_marketplace("dracula-theme", "theme-dracula", None)
            .await
            .unwrap();
        assert_eq!(loaded.manifest.publisher, "dracula-theme");
        assert_eq!(loaded.manifest.name, "theme-dracula");
        assert!(loaded.root_dir.join("package.json").is_file());

        let _ = std::fs::remove_dir_all(&temp_ext_dir);
    }
}
