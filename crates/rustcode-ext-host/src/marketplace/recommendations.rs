//! Workspace extension recommendations parser (`.vscode/extensions.json`),
//! file-extension-based workspace discovery, and popular fallback.

use super::catalog::{curated_catalog, map_file_extension_to_recommendations};
use rustcode_platform::configuration::strip_json_comments;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

/// Default maximum files scanned during shallow workspace file-extension discovery.
pub const DEFAULT_WORKSPACE_SCAN_MAX_FILES: usize = 512;
/// Default maximum directory depth during workspace file-extension discovery.
const MAX_SCAN_DEPTH: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RecommendationSource {
    /// Explicitly listed in `.vscode/extensions.json` `recommendations`.
    WorkspaceConfig,
    /// Inferred from file extensions present in the workspace (e.g. `rs`, `py`, `cpp`).
    WorkspaceFileExtension { extension: String },
    /// Popular Open VSX extension fallback when workspace has few/no explicit recommendations.
    PopularFallback,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionRecommendation {
    pub id: String,
    pub source: RecommendationSource,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceExtensionsRecommendations {
    #[serde(default)]
    pub recommendations: Vec<String>,
    #[serde(default)]
    pub unwanted_recommendations: Vec<String>,
}

impl WorkspaceExtensionsRecommendations {
    pub fn parse_jsonc(raw: &str) -> Result<Self, String> {
        let stripped = strip_json_comments(raw);
        let parsed: Self = serde_json::from_str(&stripped)
            .map_err(|e| format!("Invalid .vscode/extensions.json: {}", e))?;
        Ok(Self {
            recommendations: dedup_preserving_order(parsed.recommendations),
            unwanted_recommendations: dedup_preserving_order(parsed.unwanted_recommendations),
        })
    }

    pub fn load_from_workspace(workspace_root: &Path) -> Result<Self, String> {
        let path = rustcode_platform::AppPaths::workspace_paths(workspace_root)
            .extensions_recommendations_file();
        match std::fs::read_to_string(&path) {
            Ok(content) => Self::parse_jsonc(&content),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("Failed to read '{}': {}", path.display(), e)),
        }
    }

    /// Return recommended extension IDs not yet installed, not unwanted, and not dismissed.
    pub fn pending_recommendations(
        &self,
        installed_ids: &[String],
        dismissed_ids: &HashSet<String>,
    ) -> Vec<String> {
        let installed_lower: HashSet<String> = installed_ids
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .collect();
        let unwanted_lower: HashSet<String> = self
            .unwanted_recommendations
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .collect();
        let dismissed_lower: HashSet<String> = dismissed_ids
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .collect();

        self.recommendations
            .iter()
            .filter(|rec| {
                let low = rec.trim().to_ascii_lowercase();
                !low.is_empty()
                    && !installed_lower.contains(&low)
                    && !unwanted_lower.contains(&low)
                    && !dismissed_lower.contains(&low)
            })
            .cloned()
            .collect()
    }
}

/// Bounded shallow scan of `workspace_root` collecting observed lowercase file extensions
/// (and special filenames such as `dockerfile`), skipping build/VCS dirs and symlinks.
pub fn discover_workspace_file_extensions(workspace_root: &Path, max_files: usize) -> Vec<String> {
    if !workspace_root.is_dir() || max_files == 0 {
        return Vec::new();
    }
    let mut found = HashSet::new();
    let mut visited_files = 0usize;
    let mut stack = vec![(workspace_root.to_path_buf(), 0usize)];

    while let Some((dir, depth)) = stack.pop() {
        if visited_files >= max_files {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if visited_files >= max_files {
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let name_low = name.to_ascii_lowercase();
            if ft.is_dir() {
                if depth < MAX_SCAN_DEPTH
                    && !matches!(
                        name_low.as_str(),
                        ".git"
                            | ".hg"
                            | ".svn"
                            | "node_modules"
                            | "target"
                            | "dist"
                            | "build"
                            | "out"
                            | ".venv"
                            | "venv"
                            | "__pycache__"
                    )
                {
                    stack.push((entry.path(), depth + 1));
                }
                continue;
            }
            if ft.is_file() {
                visited_files += 1;
                if name_low == "dockerfile" || name_low.starts_with("dockerfile.") {
                    found.insert("dockerfile".to_string());
                } else if let Some(ext) = entry
                    .path()
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.trim().to_ascii_lowercase())
                    .filter(|e| !e.is_empty())
                {
                    found.insert(ext);
                }
            }
        }
    }

    let mut out: Vec<String> = found.into_iter().collect();
    out.sort();
    out
}

/// Compute prioritized extension recommendations combining:
/// 1. `.vscode/extensions.json` `recommendations` (excluding `unwantedRecommendations`),
/// 2. file-extension-based recommendations discovered from `workspace_root`, and
/// 3. popular curated fallback extensions (when `include_popular_fallback` is true).
///
/// Already-installed, unwanted, and dismissed extension IDs are filtered out case-insensitively.
pub fn compute_recommendations(
    workspace_root: Option<&Path>,
    installed_ids: &[String],
    dismissed_ids: &HashSet<String>,
    include_popular_fallback: bool,
    max_popular: usize,
) -> Vec<ExtensionRecommendation> {
    let ws_recs = workspace_root
        .and_then(|root| WorkspaceExtensionsRecommendations::load_from_workspace(root).ok())
        .unwrap_or_default();

    let mut excluded: HashSet<String> = installed_ids
        .iter()
        .chain(ws_recs.unwanted_recommendations.iter())
        .chain(dismissed_ids.iter())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut out = Vec::new();

    // 1. Explicit `.vscode/extensions.json` recommendations
    for id in ws_recs.recommendations {
        let low = id.trim().to_ascii_lowercase();
        if !low.is_empty() && excluded.insert(low) {
            out.push(ExtensionRecommendation {
                id,
                source: RecommendationSource::WorkspaceConfig,
            });
        }
    }

    // 2. File-extension-based recommendations
    if let Some(root) = workspace_root {
        let exts = discover_workspace_file_extensions(root, DEFAULT_WORKSPACE_SCAN_MAX_FILES);
        for ext in exts {
            for &rec_id in map_file_extension_to_recommendations(&ext) {
                let low = rec_id.to_ascii_lowercase();
                if excluded.insert(low) {
                    out.push(ExtensionRecommendation {
                        id: rec_id.to_string(),
                        source: RecommendationSource::WorkspaceFileExtension {
                            extension: ext.clone(),
                        },
                    });
                }
            }
        }
    }

    // 3. Popular fallback
    if include_popular_fallback && max_popular > 0 {
        let mut popular = curated_catalog();
        popular.sort_by_key(|m| std::cmp::Reverse(m.download_count.unwrap_or(0)));
        let mut added = 0usize;
        for meta in popular {
            if added >= max_popular {
                break;
            }
            let id = meta.id();
            if excluded.insert(id.to_ascii_lowercase()) {
                out.push(ExtensionRecommendation {
                    id,
                    source: RecommendationSource::PopularFallback,
                });
                added += 1;
            }
        }
    }

    out
}

fn dedup_preserving_order(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim().to_string();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if seen.insert(low) {
            out.push(trimmed);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_workspace_extensions_recommendations_filtering() {
        let raw = r#"{
            // Recommended extensions for Rust + TS
            "recommendations": [
                "rust-lang.rust-analyzer",
                "esbenp.prettier-vscode",
                "dbaeumer.vscode-eslint",
            ],
            "unwantedRecommendations": [
                "esbenp.prettier-vscode",
            ]
        }"#;
        let recs = WorkspaceExtensionsRecommendations::parse_jsonc(raw).unwrap();
        assert_eq!(recs.recommendations.len(), 3);
        let installed = vec!["RUST-LANG.rust-analyzer".to_string()];
        let dismissed = HashSet::new();
        let pending = recs.pending_recommendations(&installed, &dismissed);
        assert_eq!(pending, vec!["dbaeumer.vscode-eslint".to_string()]);
    }

    #[test]
    fn test_compute_recommendations_combines_config_file_ext_and_popular() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
        std::fs::write(
            tmp.path().join(".vscode/extensions.json"),
            r#"{
                "recommendations": ["eamodio.gitlens"],
                "unwantedRecommendations": ["ms-python.python"]
            }"#,
        )
        .unwrap();
        std::fs::write(tmp.path().join("main.cpp"), "int main() {}").unwrap();
        std::fs::write(tmp.path().join("script.py"), "print(1)").unwrap();

        let recs = compute_recommendations(Some(tmp.path()), &[], &HashSet::new(), true, 2);
        assert_eq!(recs[0].id, "eamodio.gitlens");
        assert_eq!(recs[0].source, RecommendationSource::WorkspaceConfig);
        assert!(recs
            .iter()
            .any(|r| r.id == "llvm-vs-code-extensions.vscode-clangd"));
        // Unwanted python must stay excluded even though script.py exists and python is #1 popular
        assert!(!recs.iter().any(|r| r.id == "ms-python.python"));
        assert!(recs
            .iter()
            .any(|r| r.source == RecommendationSource::PopularFallback));
    }
}
