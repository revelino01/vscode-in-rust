//! Tier 2 E2E tests for Phase 12 M2: Security Audit Fixes
//! (.vsix zip-slip / zip-bomb / symlink / ADS / SHA-256, Webview localResourceRoots, remote fs.* sandbox).

use phase12_e2e::TempWorkspace;
use rustcode_ext_host::marketplace::downloader::{sha256_hex, VsixUnpackLimits};
use rustcode_ext_host::marketplace::types::MarketplaceError;
use rustcode_ext_host::marketplace::{
    ExtensionDownloader, ExtensionFiles, ExtensionInstaller, ExtensionMetadata, MarketplaceClient,
    MockHttpTransport,
};
use rustcode_ext_host::webview::resolve_webview_local_resource;
use rustcode_remote::{RemoteClient, RemoteError, RemoteServer, ServerConfig};
use std::io::Write;
use std::sync::Arc;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn build_zip(entries: &[(&str, &[u8], Option<u32>, zip::CompressionMethod)]) -> Vec<u8> {
    let mut cur = std::io::Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        for (name, content, mode, method) in entries {
            let opts = SimpleFileOptions::default().compression_method(*method);
            // `unix_permissions` keeps only the 0o777 bits, so a symlink file-type mode must be
            // written as a real symlink entry (target = content).
            if mode.is_some_and(|m| m & 0o170_000 == 0o120_000) {
                let target = String::from_utf8_lossy(content).into_owned();
                zw.add_symlink(*name, target, opts).unwrap();
                continue;
            }
            let opts = match mode {
                Some(m) => opts.unix_permissions(*m),
                None => opts,
            };
            zw.start_file(*name, opts).unwrap();
            zw.write_all(content).unwrap();
        }
        zw.finish().unwrap();
    }
    cur.into_inner()
}

fn valid_manifest(pub_name: &str, ext_name: &str) -> Vec<u8> {
    format!(
        r#"{{"name":"{ext_name}","publisher":"{pub_name}","version":"1.2.3","engines":{{"vscode":"^1.80.0"}}}}"#
    )
    .into_bytes()
}

#[test]
fn vsix_rejects_zip_slip_symlinks_ads_and_zip_bombs() {
    let tmp = TempWorkspace::new("phase12_vsix_sec");
    let manifest = valid_manifest("Acme", "safe");

    // 1. Zip-slip traversal
    let traversal_zip = build_zip(&[
        ("extension/package.json", &manifest, None, zip::CompressionMethod::Stored),
        ("extension/../../evil.txt", b"pwned", None, zip::CompressionMethod::Stored),
    ]);
    let target = tmp.path().join("target_slip");
    assert!(matches!(
        ExtensionDownloader::unpack_vsix(&traversal_zip, &target),
        Err(MarketplaceError::Archive(_))
    ));
    assert!(!target.exists());
    assert!(!tmp.path().join("evil.txt").exists());

    // 2. Alternate data stream ':' / drive letter
    let ads_zip = build_zip(&[
        ("extension/package.json", &manifest, None, zip::CompressionMethod::Stored),
        ("extension/file.txt:Zone.Identifier", b"ads", None, zip::CompressionMethod::Stored),
    ]);
    assert!(ExtensionDownloader::unpack_vsix(&ads_zip, &tmp.path().join("target_ads")).is_err());

    // 3. Unix symlink entry mode (0o120777)
    let symlink_zip = build_zip(&[
        ("extension/package.json", &manifest, None, zip::CompressionMethod::Stored),
        (
            "extension/link.txt",
            b"/etc/passwd",
            Some(0o120777),
            zip::CompressionMethod::Stored,
        ),
    ]);
    assert!(ExtensionDownloader::unpack_vsix(&symlink_zip, &tmp.path().join("target_link")).is_err());

    // 4. Zip-bomb total uncompressed byte limit and entry count limit
    let payload = vec![b'A'; 4096];
    let oversized_zip = build_zip(&[
        ("extension/package.json", &manifest, None, zip::CompressionMethod::Deflated),
        ("extension/big.bin", &payload, None, zip::CompressionMethod::Deflated),
    ]);
    let tight_limits = VsixUnpackLimits {
        max_entries: 1,
        ..VsixUnpackLimits::default()
    };
    assert!(ExtensionDownloader::unpack_vsix_with_limits(
        &oversized_zip,
        &tmp.path().join("target_count"),
        tight_limits
    )
    .is_err());

    let byte_limits = VsixUnpackLimits {
        max_total_uncompressed_bytes: 512,
        ..VsixUnpackLimits::default()
    };
    assert!(ExtensionDownloader::unpack_vsix_with_limits(
        &oversized_zip,
        &tmp.path().join("target_bytes"),
        byte_limits
    )
    .is_err());
}

#[tokio::test]
async fn marketplace_install_verifies_sha256_and_sanitizes_identifiers() {
    let tmp = TempWorkspace::new("phase12_mkt_sec");
    let ext_dir = tmp.mkdir("extensions");
    let vsix = build_zip(&[(
        "extension/package.json",
        &valid_manifest("Acme", "hello"),
        None,
        zip::CompressionMethod::Stored,
    )]);
    let digest = sha256_hex(&vsix);

    let transport = Arc::new(MockHttpTransport::new());
    let url = "https://open-vsx.org/api/Acme/hello/latest/file/Acme.hello-1.2.3.vsix";
    transport.set_response(url, vsix);

    let meta_bad_hash = ExtensionMetadata {
        namespace: "Acme".to_string(),
        name: "hello".to_string(),
        version: "1.2.3".to_string(),
        files: Some(ExtensionFiles {
            download: Some(url.to_string()),
            sha256: Some("0".repeat(64)),
            ..Default::default()
        }),
        ..Default::default()
    };
    transport.set_response(
        "https://open-vsx.org/api/Acme/hello",
        serde_json::to_vec(&meta_bad_hash).unwrap(),
    );

    let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport.clone()));
    let installer = ExtensionInstaller::new(Arc::clone(&client), &ext_dir);

    // Unsafe identifier rejected
    assert!(installer
        .install_from_marketplace("..", "CON", None)
        .await
        .is_err());

    // Mismatched SHA-256 rejected before extraction
    assert!(installer
        .install_from_marketplace("Acme", "hello", None)
        .await
        .is_err());
    assert!(!ext_dir.join("Acme.hello-1.2.3").exists());

    // Valid SHA-256 succeeds atomically
    let meta_ok = ExtensionMetadata {
        files: Some(ExtensionFiles {
            download: Some(url.to_string()),
            sha256: Some(digest),
            ..Default::default()
        }),
        ..meta_bad_hash
    };
    transport.set_response(
        "https://open-vsx.org/api/Acme/hello",
        serde_json::to_vec(&meta_ok).unwrap(),
    );
    let installed = installer
        .install_from_marketplace("Acme", "hello", None)
        .await
        .expect("valid sha256 install succeeds");
    assert_eq!(installed.manifest.name, "hello");
    assert!(ext_dir.join("Acme.hello-1.2.3/package.json").is_file());
}

#[test]
fn webview_local_resource_roots_enforced() {
    let tmp = TempWorkspace::new("phase12_wv_sec");
    let root = tmp.mkdir("media");
    let asset = tmp.write_file("media/script.js", "console.log('ok');");
    tmp.write_file("outside/secret.txt", "top-secret");

    // Empty localResourceRoots denies all files
    assert!(resolve_webview_local_resource(&asset.to_string_lossy(), &[]).is_err());

    // Valid inside root succeeds
    let resolved = resolve_webview_local_resource(
        &asset.to_string_lossy(),
        std::slice::from_ref(&root),
    )
    .expect("file inside root resolves");
    assert_eq!(resolved, asset.canonicalize().unwrap());

    // Traversal and ADS attempts rejected
    let traversal = format!("{}/../outside/secret.txt", root.display());
    assert!(resolve_webview_local_resource(&traversal, std::slice::from_ref(&root)).is_err());
    assert!(resolve_webview_local_resource("file:///media/%2e%2e/outside/secret.txt", &[root.clone()]).is_err());
    assert!(resolve_webview_local_resource("file:///media/script.js:ads", &[root]).is_err());
}

#[tokio::test]
async fn remote_server_fs_roots_sandbox_blocks_outside_and_symlink_escape() {
    let tmp = TempWorkspace::new("phase12_remote_sec");
    let allowed = tmp.mkdir("allowed");
    let outside = tmp.mkdir("outside");
    let inside_file = tmp.write_file("allowed/hello.txt", "remote-ok");
    let outside_file = tmp.write_file("outside/secret.txt", "do-not-read");

    let cfg = ServerConfig {
        fs_roots: vec![allowed.clone()],
        ..Default::default()
    };
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (sr, sw) = tokio::io::split(server_io);
    let session = RemoteServer::new(cfg).serve(sr, sw);
    tokio::spawn(session.wait());
    let (cr, cw) = tokio::io::split(client_io);
    let client = RemoteClient::connect_io(cr, cw, None)
        .await
        .expect("connect remote loopback");

    let bytes = client
        .read_file(&inside_file.to_string_lossy())
        .await
        .expect("read inside fs_root succeeds");
    assert_eq!(bytes, b"remote-ok");

    let err = client
        .read_file(&outside_file.to_string_lossy())
        .await
        .expect_err("read outside fs_root rejected");
    assert_eq!(err.code, RemoteError::NO_PERMISSIONS);

    let write_err = client
        .write_file(
            &allowed.join("../outside/pwned.txt").to_string_lossy(),
            b"bad",
            true,
            true,
        )
        .await
        .expect_err("write traversal rejected");
    assert_eq!(write_err.code, RemoteError::NO_PERMISSIONS);
    assert!(!tmp.path().join("outside/pwned.txt").exists());

    #[cfg(unix)]
    {
        let link_path = allowed.join("escape_link.txt");
        std::os::unix::fs::symlink(&outside_file, &link_path).unwrap();
        let sym_err = client
            .read_file(&link_path.to_string_lossy())
            .await
            .expect_err("symlink escaping fs_root rejected");
        assert_eq!(sym_err.code, RemoteError::NO_PERMISSIONS);
        assert!(outside_file.exists());
    }
}
