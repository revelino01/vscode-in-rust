//! Dual Local-UI + Remote-Workspace extension host split and remote `.vsix` install/uninstall/list
//! helpers mirroring VS Code's `extensionKind` resolution rules.

#![forbid(unsafe_code)]

use crate::protocol::{RemoteError, RemoteExtensionInfo};
use crate::tls::{constant_time_token_eq, normalize_sha256_fingerprint, sha256_hex};
use rustcode_ext_host::ExtensionManifest;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};

/// Maximum accepted `.vsix` archive payload size (128 MiB).
pub const MAX_VSIX_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;
/// Maximum total extracted size across all entries of a `.vsix` (512 MiB; zip-bomb guard).
pub const MAX_VSIX_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum file count extracted from a single `.vsix`.
pub const MAX_VSIX_ENTRIES: usize = 20_000;

/// RPC method names for remote extension management.
pub const METHOD_INSTALL_EXTENSION: &str = "extensions.install";
pub const METHOD_UNINSTALL_EXTENSION: &str = "extensions.uninstall";
pub const METHOD_LIST_EXTENSIONS: &str = "extensions.list";

/// Where an extension runs when connected to a remote window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExtHostPlacement {
    /// Runs on the local desktop UI extension host (themes, keymaps, language packs, `["ui"]`).
    LocalUi,
    /// Runs on the remote host's `rustcode-server` extension host (LSPs, debuggers, linters, `["workspace"]`).
    RemoteWorkspace,
}

impl ExtHostPlacement {
    /// Short badge text shown in the Remote Explorer / Extensions views.
    pub fn badge(self) -> &'static str {
        match self {
            Self::LocalUi => "Local UI",
            Self::RemoteWorkspace => "Remote",
        }
    }
}

/// Extension metadata relevant to deciding [`ExtHostPlacement`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionPlacementInput {
    pub id: String,
    pub extension_kind: Vec<String>,
    pub has_main: bool,
    pub has_browser: bool,
    pub is_theme: bool,
    pub is_keymap: bool,
    pub is_language_pack: bool,
}

impl ExtensionPlacementInput {
    /// Derive placement metadata from a parsed VS Code `package.json` [`ExtensionManifest`].
    pub fn from_manifest(manifest: &ExtensionManifest) -> Self {
        let id = if manifest.publisher.is_empty() {
            manifest.name.clone()
        } else {
            format!("{}.{}", manifest.publisher, manifest.name)
        };
        let has_cat = |needle: &str| {
            manifest
                .categories
                .iter()
                .any(|c| c.eq_ignore_ascii_case(needle))
        };
        let contributes = manifest.contributes.as_ref();
        let non_empty = |len: Option<usize>| len.is_some_and(|n| n > 0);
        let is_theme = has_cat("themes")
            || contributes.is_some_and(|c| {
                non_empty(c.themes.as_ref().map(Vec::len))
                    || non_empty(c.icon_themes.as_ref().map(Vec::len))
                    || non_empty(c.product_icon_themes.as_ref().map(Vec::len))
            });
        let is_keymap = has_cat("keymaps")
            || (manifest.main.is_none()
                && contributes.is_some_and(|c| non_empty(c.keybindings.as_ref().map(Vec::len))));
        let is_language_pack = has_cat("language packs")
            || contributes.is_some_and(|c| non_empty(c.localizations.as_ref().map(Vec::len)));

        Self {
            id,
            extension_kind: manifest.extension_kind.clone(),
            has_main: manifest
                .main
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_browser: manifest
                .browser
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            is_theme,
            is_keymap,
            is_language_pack,
        }
    }
}

fn find_kind_override<'a>(
    id: &str,
    overrides: &'a BTreeMap<String, Vec<String>>,
) -> Option<&'a [String]> {
    if let Some(v) = overrides.get(id) {
        return Some(v.as_slice());
    }
    overrides
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(id))
        .map(|(_, v)| v.as_slice())
}

fn placement_from_kinds(kinds: &[String]) -> Option<ExtHostPlacement> {
    for raw in kinds {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ui" => return Some(ExtHostPlacement::LocalUi),
            "workspace" => return Some(ExtHostPlacement::RemoteWorkspace),
            _ => {}
        }
    }
    None
}

/// Resolve whether an extension runs on the local UI extension host or the remote workspace
/// extension host, following VS Code's `extensionKind` precedence:
/// 1. When `!is_remote`, every extension runs in [`ExtHostPlacement::LocalUi`].
/// 2. User setting override `remote.extensionKind[<id>]` (case-insensitive id lookup).
/// 3. Manifest `extensionKind` array (`["ui"]`, `["workspace"]`, `["ui", "workspace"]` -> first
///    recognized entry wins on desktop remote).
/// 4. Inferred defaults: themes, keymaps, language packs, and extensions without a `main`
///    entry point default to `LocalUi`; executable extensions with `main` default to
///    `RemoteWorkspace`.
pub fn resolve_extension_placement(
    input: &ExtensionPlacementInput,
    overrides: &BTreeMap<String, Vec<String>>,
    is_remote: bool,
) -> ExtHostPlacement {
    if !is_remote {
        return ExtHostPlacement::LocalUi;
    }
    if let Some(override_kinds) = find_kind_override(&input.id, overrides) {
        if let Some(place) = placement_from_kinds(override_kinds) {
            return place;
        }
    }
    if let Some(place) = placement_from_kinds(&input.extension_kind) {
        return place;
    }
    if input.is_theme || input.is_keymap || input.is_language_pack || !input.has_main {
        return ExtHostPlacement::LocalUi;
    }
    ExtHostPlacement::RemoteWorkspace
}

/// Partition extensions into `(local_ui_ids, remote_workspace_ids)` preserving input order.
pub fn partition_extensions(
    inputs: &[ExtensionPlacementInput],
    overrides: &BTreeMap<String, Vec<String>>,
    is_remote: bool,
) -> (Vec<String>, Vec<String>) {
    let mut local_ui = Vec::new();
    let mut remote_ws = Vec::new();
    for item in inputs {
        match resolve_extension_placement(item, overrides, is_remote) {
            ExtHostPlacement::LocalUi => local_ui.push(item.id.clone()),
            ExtHostPlacement::RemoteWorkspace => remote_ws.push(item.id.clone()),
        }
    }
    (local_ui, remote_ws)
}

/// Parse `remote.extensionKind` setting JSON object (`{ "pub.ext": "ui" | ["workspace", "ui"] }`).
/// Also handles dotted keys expanded into nested objects (`{ "pub": { "ext": ["ui"] } }`) as
/// produced by `ConfigurationService` merging.
pub fn parse_extension_kind_overrides(
    value: &serde_json::Value,
) -> BTreeMap<String, Vec<String>> {
    fn collect(
        prefix: &str,
        map: &serde_json::Map<String, serde_json::Value>,
        out: &mut BTreeMap<String, Vec<String>>,
    ) {
        for (key, entry) in map {
            let full_id = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            match entry {
                serde_json::Value::String(s) => {
                    let t = s.trim();
                    if !t.is_empty() {
                        out.insert(full_id, vec![t.to_string()]);
                    }
                }
                serde_json::Value::Array(arr) => {
                    let kinds: Vec<String> = arr
                        .iter()
                        .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                        .map(str::to_string)
                        .collect();
                    if !kinds.is_empty() {
                        out.insert(full_id, kinds);
                    }
                }
                serde_json::Value::Object(sub) => collect(&full_id, sub, out),
                _ => {}
            }
        }
    }
    let mut out = BTreeMap::new();
    if let Some(map) = value.as_object() {
        collect("", map, &mut out);
    }
    out
}

/// Default remote extensions directory (`~/.rustcode-server/extensions`).
pub fn default_extensions_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join(".rustcode-server").join("extensions")
}

fn validate_safe_segment(value: &str, label: &str) -> Result<(), RemoteError> {
    if value.is_empty() || value.len() > 128 {
        return Err(RemoteError::invalid_params(format!(
            "invalid {label} length"
        )));
    }
    if value == "." || value == ".." || value.contains("..") {
        return Err(RemoteError::invalid_params(format!(
            "{label} must not contain path traversal"
        )));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
    {
        return Err(RemoteError::invalid_params(format!(
            "{label} '{value}' contains disallowed characters"
        )));
    }
    Ok(())
}

/// Validate a `<publisher>.<name>` extension identifier.
pub fn validate_extension_id(id: &str) -> Result<(String, String), RemoteError> {
    let trimmed = id.trim();
    let (publisher, name) = trimmed.split_once('.').ok_or_else(|| {
        RemoteError::invalid_params(format!(
            "invalid extension id '{id}': expected '<publisher>.<name>'"
        ))
    })?;
    validate_safe_segment(publisher, "extension publisher")?;
    validate_safe_segment(name, "extension name")?;
    if name.contains('.') {
        return Err(RemoteError::invalid_params(format!(
            "invalid extension id '{id}': multiple dots"
        )));
    }
    Ok((publisher.to_string(), name.to_string()))
}

fn safe_relative_zip_path(raw: &str) -> Result<Option<PathBuf>, RemoteError> {
    if raw.contains('\0') {
        return Err(RemoteError::invalid_params(
            "VSIX entry path contains NUL byte",
        ));
    }
    let normalized = raw.replace('\\', "/");
    let stripped = match normalized.strip_prefix("extension/") {
        Some(rest) => rest,
        None => return Ok(None),
    };
    if stripped.is_empty() {
        return Ok(None);
    }
    let mut rel = PathBuf::new();
    for comp in Path::new(stripped).components() {
        match comp {
            Component::Normal(seg) => rel.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(RemoteError::new(
                    RemoteError::NO_PERMISSIONS,
                    format!("VSIX entry '{raw}' escapes extension directory"),
                ));
            }
        }
    }
    if rel.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(rel))
    }
}

/// Install a `.vsix` archive atomically into `extensions_dir/<publisher>.<name>-<version>/`.
/// Enforces archive size, entry count, uncompressed byte caps, zip-slip traversal rejection,
/// and optional SHA-256 verification.
pub fn install_vsix_bytes(
    extensions_dir: &Path,
    vsix_bytes: &[u8],
    force: bool,
    expected_sha256: Option<&str>,
) -> Result<RemoteExtensionInfo, RemoteError> {
    if vsix_bytes.is_empty() {
        return Err(RemoteError::invalid_params("empty VSIX payload"));
    }
    if vsix_bytes.len() > MAX_VSIX_ARCHIVE_BYTES {
        return Err(RemoteError::invalid_params(format!(
            "VSIX payload ({} bytes) exceeds {} byte limit",
            vsix_bytes.len(),
            MAX_VSIX_ARCHIVE_BYTES
        )));
    }
    if let Some(expected) = expected_sha256 {
        let expected_norm = normalize_sha256_fingerprint(expected)?;
        let actual = sha256_hex(vsix_bytes);
        if !constant_time_token_eq(&actual, &expected_norm) {
            return Err(RemoteError::new(
                RemoteError::NO_PERMISSIONS,
                format!("VSIX SHA-256 mismatch: expected {expected_norm}, got {actual}"),
            ));
        }
    }

    let mut archive = zip::ZipArchive::new(Cursor::new(vsix_bytes))
        .map_err(|e| RemoteError::invalid_params(format!("invalid VSIX zip archive: {e}")))?;
    if archive.len() > MAX_VSIX_ENTRIES {
        return Err(RemoteError::invalid_params(format!(
            "VSIX contains {} entries (limit {MAX_VSIX_ENTRIES})",
            archive.len()
        )));
    }

    // Locate and validate extension/package.json first.
    let manifest: ExtensionManifest = {
        let mut pkg_file = archive.by_name("extension/package.json").map_err(|_| {
            RemoteError::invalid_params("VSIX archive missing 'extension/package.json'")
        })?;
        let mut pkg_text = String::new();
        pkg_file
            .by_ref()
            .take(4 * 1024 * 1024)
            .read_to_string(&mut pkg_text)
            .map_err(|e| RemoteError::invalid_params(format!("cannot read package.json: {e}")))?;
        serde_json::from_str(&pkg_text)
            .map_err(|e| RemoteError::invalid_params(format!("invalid package.json: {e}")))?
    };

    validate_safe_segment(&manifest.publisher, "publisher")?;
    validate_safe_segment(&manifest.name, "name")?;
    validate_safe_segment(&manifest.version, "version")?;

    let id = format!(
        "{}.{}",
        manifest.publisher.to_ascii_lowercase(),
        manifest.name.to_ascii_lowercase()
    );
    let folder_name = format!("{id}-{}", manifest.version);
    std::fs::create_dir_all(extensions_dir)
        .map_err(|e| RemoteError::from_io(&e, "create extensions directory"))?;
    let target_dir = extensions_dir.join(&folder_name);
    if target_dir.exists() {
        if !force {
            return Err(RemoteError::new(
                RemoteError::EXISTS,
                format!("extension {id}@{} is already installed", manifest.version),
            ));
        }
        std::fs::remove_dir_all(&target_dir)
            .map_err(|e| RemoteError::from_io(&e, "remove existing extension"))?;
    }

    let mut nonce = [0u8; 8];
    let _ = getrandom::getrandom(&mut nonce);
    let stage_name = format!(".staging-{folder_name}-{}", crate::authority::hex_encode(&nonce));
    let stage_dir = extensions_dir.join(stage_name);
    std::fs::create_dir_all(&stage_dir)
        .map_err(|e| RemoteError::from_io(&e, "create extension staging dir"))?;

    let extract_res = (|| -> Result<(), RemoteError> {
        let mut total_written = 0u64;
        let mut buf = [0u8; 16 * 1024];
        for i in 0..archive.len() {
            let mut entry = archive
                .by_index(i)
                .map_err(|e| RemoteError::invalid_params(format!("corrupt VSIX entry {i}: {e}")))?;
            let entry_name = entry
                .name()
                .map_err(|e| RemoteError::invalid_params(format!("invalid VSIX entry name: {e}")))?
                .into_owned();
            if entry.is_symlink() {
                return Err(RemoteError::new(
                    RemoteError::NO_PERMISSIONS,
                    format!("VSIX refuses symlink entry '{entry_name}'"),
                ));
            }
            let Some(rel) = safe_relative_zip_path(&entry_name)? else {
                continue;
            };
            let dest = stage_dir.join(&rel);
            if entry.is_dir() {
                std::fs::create_dir_all(&dest)
                    .map_err(|e| RemoteError::from_io(&e, "extract dir"))?;
                continue;
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| RemoteError::from_io(&e, "extract parent dir"))?;
            }
            let mut out = std::fs::File::create(&dest)
                .map_err(|e| RemoteError::from_io(&e, "create extracted file"))?;
            loop {
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| RemoteError::from_io(&e, "read VSIX entry"))?;
                if n == 0 {
                    break;
                }
                total_written = total_written.saturating_add(n as u64);
                if total_written > MAX_VSIX_EXTRACTED_BYTES {
                    return Err(RemoteError::invalid_params(format!(
                        "VSIX uncompressed size exceeds {MAX_VSIX_EXTRACTED_BYTES} bytes"
                    )));
                }
                std::io::Write::write_all(&mut out, &buf[..n])
                    .map_err(|e| RemoteError::from_io(&e, "write extracted file"))?;
            }
        }
        Ok(())
    })();

    if let Err(err) = extract_res {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(err);
    }

    if let Err(e) = std::fs::rename(&stage_dir, &target_dir) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(RemoteError::from_io(&e, "finalize extension install"));
    }

    Ok(RemoteExtensionInfo {
        id,
        publisher: manifest.publisher,
        name: manifest.name,
        version: manifest.version,
        display_name: manifest.display_name,
        description: manifest.description,
        extension_kind: manifest.extension_kind,
        install_path: target_dir.display().to_string(),
    })
}

/// List all extensions installed under `extensions_dir`.
pub fn list_installed_extensions(
    extensions_dir: &Path,
) -> Result<Vec<RemoteExtensionInfo>, RemoteError> {
    if !extensions_dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(extensions_dir)
        .map_err(|e| RemoteError::from_io(&e, "read extensions dir"))?
    {
        let entry = entry.map_err(|e| RemoteError::from_io(&e, "read extension entry"))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let pkg_path = dir.join("package.json");
        let Ok(text) = std::fs::read_to_string(&pkg_path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<ExtensionManifest>(&text) else {
            continue;
        };
        if manifest.publisher.is_empty() || manifest.name.is_empty() {
            continue;
        }
        let id = format!(
            "{}.{}",
            manifest.publisher.to_ascii_lowercase(),
            manifest.name.to_ascii_lowercase()
        );
        out.push(RemoteExtensionInfo {
            id,
            publisher: manifest.publisher,
            name: manifest.name,
            version: manifest.version,
            display_name: manifest.display_name,
            description: manifest.description,
            extension_kind: manifest.extension_kind,
            install_path: dir.display().to_string(),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.version.cmp(&b.version)));
    Ok(out)
}

/// Uninstall all versions of `extension_id` (`<publisher>.<name>`) from `extensions_dir`.
/// Returns the removed directory names.
pub fn uninstall_extension(
    extensions_dir: &Path,
    extension_id: &str,
) -> Result<Vec<String>, RemoteError> {
    let (pub_id, ext_name) = validate_extension_id(extension_id)?;
    let target_id = format!(
        "{}.{}",
        pub_id.to_ascii_lowercase(),
        ext_name.to_ascii_lowercase()
    );
    let installed = list_installed_extensions(extensions_dir)?;
    let canon_root = std::fs::canonicalize(extensions_dir)
        .map(rustcode_platform::fs::strip_windows_verbatim_prefix)
        .map_err(|e| RemoteError::from_io(&e, "canonicalize extensions dir"))?;
    let mut removed = Vec::new();
    for ext in installed {
        if ext.id.eq_ignore_ascii_case(&target_id) {
            let path = PathBuf::from(&ext.install_path);
            let canon = std::fs::canonicalize(&path)
                .map(rustcode_platform::fs::strip_windows_verbatim_prefix)
                .map_err(|e| RemoteError::from_io(&e, "canonicalize extension dir"))?;
            if !rustcode_platform::path_starts_with(&canon, &canon_root) || canon == canon_root {
                return Err(RemoteError::new(
                    RemoteError::NO_PERMISSIONS,
                    "refusing to remove path outside extensions directory",
                ));
            }
            std::fs::remove_dir_all(&canon)
                .map_err(|e| RemoteError::from_io(&e, "remove extension dir"))?;
            if let Some(fname) = canon.file_name().map(|n| n.to_string_lossy().to_string()) {
                removed.push(fname);
            }
        }
    }
    if removed.is_empty() {
        return Err(RemoteError::new(
            RemoteError::NOT_FOUND,
            format!("extension '{target_id}' is not installed"),
        ));
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn make_vsix(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default();
            for (name, data) in entries {
                zip.start_file(*name, opts).unwrap();
                zip.write_all(data).unwrap();
            }
            zip.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn placement_follows_vscode_extension_kind_and_defaults() {
        let overrides = parse_extension_kind_overrides(&serde_json::json!({
            "acme.lsp": "ui",
            "Acme.Theme": ["workspace", "ui"]
        }));

        let lsp = ExtensionPlacementInput {
            id: "rust-lang.rust-analyzer".into(),
            has_main: true,
            ..Default::default()
        };
        assert_eq!(
            resolve_extension_placement(&lsp, &overrides, true),
            ExtHostPlacement::RemoteWorkspace
        );
        assert_eq!(
            resolve_extension_placement(&lsp, &overrides, false),
            ExtHostPlacement::LocalUi
        );

        let theme = ExtensionPlacementInput {
            id: "dracula.theme".into(),
            is_theme: true,
            has_main: false,
            ..Default::default()
        };
        assert_eq!(
            resolve_extension_placement(&theme, &overrides, true),
            ExtHostPlacement::LocalUi
        );

        let keymap = ExtensionPlacementInput {
            id: "vscodevim.keymap".into(),
            is_keymap: true,
            ..Default::default()
        };
        assert_eq!(
            resolve_extension_placement(&keymap, &overrides, true),
            ExtHostPlacement::LocalUi
        );

        let lang_pack = ExtensionPlacementInput {
            id: "ms-ceintl.vscode-language-pack-ja".into(),
            is_language_pack: true,
            ..Default::default()
        };
        assert_eq!(
            resolve_extension_placement(&lang_pack, &overrides, true),
            ExtHostPlacement::LocalUi
        );

        let ui_pref = ExtensionPlacementInput {
            id: "pub.ui-first".into(),
            extension_kind: vec!["ui".into(), "workspace".into()],
            has_main: true,
            ..Default::default()
        };
        assert_eq!(
            resolve_extension_placement(&ui_pref, &overrides, true),
            ExtHostPlacement::LocalUi
        );

        let ws_pref = ExtensionPlacementInput {
            id: "pub.ws-first".into(),
            extension_kind: vec!["workspace".into(), "ui".into()],
            has_main: false,
            ..Default::default()
        };
        assert_eq!(
            resolve_extension_placement(&ws_pref, &overrides, true),
            ExtHostPlacement::RemoteWorkspace
        );

        // User override beats inferred/manifest defaults (case-insensitive id).
        let overridden_lsp = ExtensionPlacementInput {
            id: "ACME.LSP".into(),
            extension_kind: vec!["workspace".into()],
            has_main: true,
            ..Default::default()
        };
        assert_eq!(
            resolve_extension_placement(&overridden_lsp, &overrides, true),
            ExtHostPlacement::LocalUi
        );
        let overridden_theme = ExtensionPlacementInput {
            id: "acme.theme".into(),
            is_theme: true,
            ..Default::default()
        };
        assert_eq!(
            resolve_extension_placement(&overridden_theme, &overrides, true),
            ExtHostPlacement::RemoteWorkspace
        );

        let (local, remote) = partition_extensions(&[lsp, theme, ui_pref, ws_pref], &overrides, true);
        assert_eq!(local, vec!["dracula.theme", "pub.ui-first"]);
        assert_eq!(remote, vec!["rust-lang.rust-analyzer", "pub.ws-first"]);
    }

    #[test]
    fn vsix_install_list_uninstall_and_security_guards() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = br#"{"publisher":"RustLang","name":"demo","version":"1.2.3","displayName":"Demo","extensionKind":["workspace"]}"#;
        let vsix = make_vsix(&[
            ("extension/package.json", pkg),
            ("extension/dist/main.js", b"module.exports = {};"),
            ("[Content_Types].xml", b"<Types/>"),
        ]);
        let digest = sha256_hex(&vsix);

        // Wrong SHA-256 rejected.
        assert_eq!(
            install_vsix_bytes(dir.path(), &vsix, false, Some(&"0".repeat(64)))
                .unwrap_err()
                .code,
            RemoteError::NO_PERMISSIONS
        );

        // Valid install succeeds.
        let info = install_vsix_bytes(dir.path(), &vsix, false, Some(&digest)).unwrap();
        assert_eq!(info.id, "rustlang.demo");
        assert_eq!(info.version, "1.2.3");
        assert!(Path::new(&info.install_path).join("dist/main.js").is_file());

        // Duplicate without force fails; with force succeeds.
        assert_eq!(
            install_vsix_bytes(dir.path(), &vsix, false, None)
                .unwrap_err()
                .code,
            RemoteError::EXISTS
        );
        assert!(install_vsix_bytes(dir.path(), &vsix, true, None).is_ok());

        // List returns installed extension.
        let listed = list_installed_extensions(dir.path()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "rustlang.demo");

        // Uninstall removes it (case-insensitive).
        let removed = uninstall_extension(dir.path(), "RustLang.Demo").unwrap();
        assert_eq!(removed, vec!["rustlang.demo-1.2.3"]);
        assert!(list_installed_extensions(dir.path()).unwrap().is_empty());

        // Zip-slip traversal rejected.
        let evil = make_vsix(&[
            ("extension/package.json", pkg),
            ("extension/../../escape.txt", b"pwn"),
        ]);
        assert_eq!(
            install_vsix_bytes(dir.path(), &evil, true, None)
                .unwrap_err()
                .code,
            RemoteError::NO_PERMISSIONS
        );
        assert!(!dir.path().join("escape.txt").exists());
    }
}
