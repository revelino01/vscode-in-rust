//! Curated offline Open VSX catalog & deterministic query/sort fallback powered by
//! the verified `marketplace_query` engine.

use super::marketplace_query::{parse_marketplace_query, parse_semver};
use super::types::{ExtensionFiles, ExtensionMetadata, MarketplacePage, SearchResponse};

/// Map a lowercase file extension (without leading dot, e.g. `"rs"`, `"py"`, `"cpp"`)
/// or special filename (e.g. `"dockerfile"`) to recommended Open VSX extension IDs.
pub fn map_file_extension_to_recommendations(ext: &str) -> &'static [&'static str] {
    match ext.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
        "rs" | "toml" => &["rust-lang.rust-analyzer"],
        "py" | "pyi" | "ipynb" => &["ms-python.python"],
        "js" | "jsx" | "mjs" | "cjs" => &["dbaeumer.vscode-eslint", "esbenp.prettier-vscode"],
        "ts" | "tsx" | "mts" | "cts" => &["dbaeumer.vscode-eslint", "esbenp.prettier-vscode"],
        "json" | "jsonc" | "css" | "scss" | "html" | "yaml" | "yml" => &["esbenp.prettier-vscode"],
        "go" | "mod" => &["golang.go"],
        "c" | "cc" | "cpp" | "cxx" | "h" | "hh" | "hpp" | "hxx" | "ino" => {
            &["llvm-vs-code-extensions.vscode-clangd"]
        }
        "md" | "markdown" | "mdx" => &["yzhang.markdown-all-in-one"],
        "dockerfile" | "dockerignore" => &["ms-azuretools.vscode-docker"],
        "http" | "rest" => &["rangav.vscode-thunder-client"],
        _ => &[],
    }
}

fn open_vsx_files(ns: &str, name: &str, version: &str) -> ExtensionFiles {
    let base = format!("https://open-vsx.org/api/{}/{}/{}/file", ns, name, version);
    ExtensionFiles {
        download: Some(format!("{}/{}.{}-{}.vsix", base, ns, name, version)),
        icon: Some(format!("{}/icon.png", base)),
        manifest: Some(format!("{}/package.json", base)),
        readme: Some(format!("{}/README.md", base)),
        changelog: Some(format!("{}/CHANGELOG.md", base)),
        license: None,
        sha256: Some(format!("{}/{}.{}-{}.sha256", base, ns, name, version)),
        signature: None,
        public_key: None,
    }
}

/// Return a curated set of 14 valid Open VSX extensions (note: proprietary `ms-vscode.cpptools`
/// does not exist on Open VSX and is replaced by the official `llvm-vs-code-extensions.vscode-clangd`).
pub fn curated_catalog() -> Vec<ExtensionMetadata> {
    vec![
        ExtensionMetadata {
            namespace: "rust-lang".to_string(),
            name: "rust-analyzer".to_string(),
            version: "0.3.2100".to_string(),
            display_name: Some("rust-analyzer".to_string()),
            namespace_display_name: Some("rust-lang".to_string()),
            description: Some("Rust language support for Visual Studio Code".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/rust-lang/rust-analyzer/0.3.2100/file/rust-lang.rust-analyzer-0.3.2100.vsix".to_string(),
            ),
            files: Some(open_vsx_files("rust-lang", "rust-analyzer", "0.3.2100")),
            download_count: Some(8_500_000),
            average_rating: Some(4.9),
            verified: true,
            categories: vec!["Programming Languages".to_string()],
            tags: vec!["rust".into(), "lsp".into(), "cargo".into(), "featured".into()],
            license: Some("MIT OR Apache-2.0".to_string()),
            repository: Some("https://github.com/rust-lang/rust-analyzer".to_string()),
            homepage: Some("https://rust-analyzer.github.io/".to_string()),
            timestamp: Some("2025-11-18T12:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "ms-python".to_string(),
            name: "python".to_string(),
            version: "2024.16.1".to_string(),
            display_name: Some("Python".to_string()),
            namespace_display_name: Some("Microsoft".to_string()),
            description: Some("Python language support with IntelliSense, linting, debugging, and Jupyter".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/ms-python/python/2024.16.1/file/ms-python.python-2024.16.1.vsix".to_string(),
            ),
            files: Some(open_vsx_files("ms-python", "python", "2024.16.1")),
            download_count: Some(140_000_000),
            average_rating: Some(4.6),
            verified: true,
            categories: vec!["Programming Languages".to_string(), "Linters".to_string()],
            tags: vec!["python".into(), "jupyter".into(), "debug".into(), "featured".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/microsoft/vscode-python".to_string()),
            timestamp: Some("2025-10-15T10:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "esbenp".to_string(),
            name: "prettier-vscode".to_string(),
            version: "11.0.0".to_string(),
            display_name: Some("Prettier - Code formatter".to_string()),
            namespace_display_name: Some("Prettier".to_string()),
            description: Some("Code formatter using prettier".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/esbenp/prettier-vscode/11.0.0/file/esbenp.prettier-vscode-11.0.0.vsix".to_string(),
            ),
            files: Some(open_vsx_files("esbenp", "prettier-vscode", "11.0.0")),
            download_count: Some(50_000_000),
            average_rating: Some(4.5),
            verified: true,
            categories: vec!["Formatters".to_string()],
            tags: vec!["formatter".into(), "prettier".into(), "javascript".into(), "typescript".into(), "featured".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/prettier/prettier-vscode".to_string()),
            timestamp: Some("2025-09-20T09:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "dbaeumer".to_string(),
            name: "vscode-eslint".to_string(),
            version: "3.0.10".to_string(),
            display_name: Some("ESLint".to_string()),
            namespace_display_name: Some("Microsoft".to_string()),
            description: Some("Integrates ESLint JavaScript into VS Code".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/dbaeumer/vscode-eslint/3.0.10/file/dbaeumer.vscode-eslint-3.0.10.vsix".to_string(),
            ),
            files: Some(open_vsx_files("dbaeumer", "vscode-eslint", "3.0.10")),
            download_count: Some(38_000_000),
            average_rating: Some(4.7),
            verified: true,
            categories: vec!["Linters".to_string()],
            tags: vec!["eslint".into(), "linter".into(), "javascript".into(), "typescript".into(), "featured".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/microsoft/vscode-eslint".to_string()),
            timestamp: Some("2025-08-12T15:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "PKief".to_string(),
            name: "material-icon-theme".to_string(),
            version: "5.14.1".to_string(),
            display_name: Some("Material Icon Theme".to_string()),
            namespace_display_name: Some("Philipp Kief".to_string()),
            description: Some("Material Design Icons for Visual Studio Code".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/PKief/material-icon-theme/5.14.1/file/PKief.material-icon-theme-5.14.1.vsix".to_string(),
            ),
            files: Some(open_vsx_files("PKief", "material-icon-theme", "5.14.1")),
            download_count: Some(25_000_000),
            average_rating: Some(4.9),
            verified: true,
            categories: vec!["Themes".to_string()],
            tags: vec!["icons".into(), "icon-theme".into(), "material".into(), "featured".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/material-extensions/vscode-material-icon-theme".to_string()),
            timestamp: Some("2025-11-01T14:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "enkia".to_string(),
            name: "tokyo-night".to_string(),
            version: "1.0.9".to_string(),
            display_name: Some("Tokyo Night".to_string()),
            namespace_display_name: Some("enkia".to_string()),
            description: Some("A clean Visual Studio Code theme celebrating the lights of Tokyo".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/enkia/tokyo-night/1.0.9/file/enkia.tokyo-night-1.0.9.vsix".to_string(),
            ),
            files: Some(open_vsx_files("enkia", "tokyo-night", "1.0.9")),
            download_count: Some(2_200_000),
            average_rating: Some(4.8),
            categories: vec!["Themes".to_string()],
            tags: vec!["theme".into(), "color-theme".into(), "dark".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/enkia/tokyo-night-vscode-theme".to_string()),
            timestamp: Some("2024-06-10T08:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "eamodio".to_string(),
            name: "gitlens".to_string(),
            version: "15.6.2".to_string(),
            display_name: Some("GitLens — Git supercharged".to_string()),
            namespace_display_name: Some("GitKraken".to_string()),
            description: Some("Supercharge Git within VS Code — visualize code authorship via Git blame".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/eamodio/gitlens/15.6.2/file/eamodio.gitlens-15.6.2.vsix".to_string(),
            ),
            files: Some(open_vsx_files("eamodio", "gitlens", "15.6.2")),
            download_count: Some(36_000_000),
            average_rating: Some(4.7),
            verified: true,
            categories: vec!["SCM Providers".to_string(), "Other".to_string()],
            tags: vec!["git".into(), "blame".into(), "scm".into(), "featured".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/gitkraken/vscode-gitlens".to_string()),
            timestamp: Some("2025-10-05T16:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "dracula-theme".to_string(),
            name: "theme-dracula".to_string(),
            version: "2.25.1".to_string(),
            display_name: Some("Dracula Official".to_string()),
            namespace_display_name: Some("Dracula Theme".to_string()),
            description: Some("Official Dracula Theme. A dark theme for many editors".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/dracula-theme/theme-dracula/2.25.1/file/dracula-theme.theme-dracula-2.25.1.vsix".to_string(),
            ),
            files: Some(open_vsx_files("dracula-theme", "theme-dracula", "2.25.1")),
            download_count: Some(7_800_000),
            average_rating: Some(4.8),
            verified: true,
            categories: vec!["Themes".to_string()],
            tags: vec!["theme".into(), "color-theme".into(), "dracula".into(), "dark".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/dracula/visual-studio-code".to_string()),
            timestamp: Some("2025-05-14T11:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "golang".to_string(),
            name: "go".to_string(),
            version: "0.44.0".to_string(),
            display_name: Some("Go".to_string()),
            namespace_display_name: Some("Go Team at Google".to_string()),
            description: Some("Rich Go language support for Visual Studio Code".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/golang/go/0.44.0/file/golang.go-0.44.0.vsix".to_string(),
            ),
            files: Some(open_vsx_files("golang", "go", "0.44.0")),
            download_count: Some(15_000_000),
            average_rating: Some(4.7),
            verified: true,
            categories: vec!["Programming Languages".to_string(), "Debuggers".to_string()],
            tags: vec!["go".into(), "golang".into(), "gopls".into(), "lsp".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/golang/vscode-go".to_string()),
            timestamp: Some("2025-09-01T13:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "llvm-vs-code-extensions".to_string(),
            name: "vscode-clangd".to_string(),
            version: "0.4.0".to_string(),
            display_name: Some("clangd".to_string()),
            namespace_display_name: Some("LLVM".to_string()),
            description: Some("C/C++ completion, navigation, diagnostics, and formatting via clangd".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/llvm-vs-code-extensions/vscode-clangd/0.4.0/file/llvm-vs-code-extensions.vscode-clangd-0.4.0.vsix".to_string(),
            ),
            files: Some(open_vsx_files("llvm-vs-code-extensions", "vscode-clangd", "0.4.0")),
            download_count: Some(4_900_000),
            average_rating: Some(4.8),
            verified: true,
            categories: vec![
                "Programming Languages".to_string(),
                "Linters".to_string(),
                "Formatters".to_string(),
            ],
            tags: vec![
                "c".into(),
                "cpp".into(),
                "c++".into(),
                "clangd".into(),
                "llvm".into(),
                "lsp".into(),
                "featured".into(),
            ],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/clangd/vscode-clangd".to_string()),
            homepage: Some("https://clangd.llvm.org/".to_string()),
            timestamp: Some("2026-01-12T10:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "ms-azuretools".to_string(),
            name: "vscode-docker".to_string(),
            version: "1.29.3".to_string(),
            display_name: Some("Docker".to_string()),
            namespace_display_name: Some("Microsoft".to_string()),
            description: Some("Makes it easy to create, manage, and debug containerized applications".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/ms-azuretools/vscode-docker/1.29.3/file/ms-azuretools.vscode-docker-1.29.3.vsix".to_string(),
            ),
            files: Some(open_vsx_files("ms-azuretools", "vscode-docker", "1.29.3")),
            download_count: Some(34_000_000),
            average_rating: Some(4.7),
            verified: true,
            categories: vec!["Other".to_string()],
            tags: vec!["docker".into(), "containers".into(), "compose".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/microsoft/vscode-docker".to_string()),
            timestamp: Some("2025-07-18T11:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "yzhang".to_string(),
            name: "markdown-all-in-one".to_string(),
            version: "3.6.2".to_string(),
            display_name: Some("Markdown All in One".to_string()),
            namespace_display_name: Some("Yu Zhang".to_string()),
            description: Some("All you need to write Markdown (keyboard shortcuts, TOC, auto preview)".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/yzhang/markdown-all-in-one/3.6.2/file/yzhang.markdown-all-in-one-3.6.2.vsix".to_string(),
            ),
            files: Some(open_vsx_files("yzhang", "markdown-all-in-one", "3.6.2")),
            download_count: Some(9_200_000),
            average_rating: Some(4.8),
            categories: vec!["Other".to_string()],
            tags: vec!["markdown".into(), "md".into(), "preview".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/yzhang-gh/vscode-markdown".to_string()),
            timestamp: Some("2025-04-02T09:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "usernamehw".to_string(),
            name: "errorlens".to_string(),
            version: "3.20.0".to_string(),
            display_name: Some("Error Lens".to_string()),
            namespace_display_name: Some("Alexander".to_string()),
            description: Some("Improve highlighting of errors, warnings and other language diagnostics".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/usernamehw/errorlens/3.20.0/file/usernamehw.errorlens-3.20.0.vsix".to_string(),
            ),
            files: Some(open_vsx_files("usernamehw", "errorlens", "3.20.0")),
            download_count: Some(7_600_000),
            average_rating: Some(4.9),
            categories: vec!["Linters".to_string(), "Other".to_string()],
            tags: vec!["diagnostics".into(), "errors".into(), "warnings".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/usernamehw/vscode-error-lens".to_string()),
            timestamp: Some("2025-11-10T17:00:00Z".to_string()),
            ..Default::default()
        },
        ExtensionMetadata {
            namespace: "rangav".to_string(),
            name: "vscode-thunder-client".to_string(),
            version: "2.27.3".to_string(),
            display_name: Some("Thunder Client".to_string()),
            namespace_display_name: Some("Thunder Client".to_string()),
            description: Some("Lightweight Rest API Client Extension for Visual Studio Code".to_string()),
            download_url: Some(
                "https://open-vsx.org/api/rangav/vscode-thunder-client/2.27.3/file/rangav.vscode-thunder-client-2.27.3.vsix".to_string(),
            ),
            files: Some(open_vsx_files("rangav", "vscode-thunder-client", "2.27.3")),
            download_count: Some(5_400_000),
            average_rating: Some(4.8),
            categories: vec!["Testing".to_string(), "Other".to_string()],
            tags: vec!["rest".into(), "http".into(), "api".into(), "client".into()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/rangav/thunder-client-support".to_string()),
            timestamp: Some("2025-10-28T12:00:00Z".to_string()),
            ..Default::default()
        },
    ]
}

/// Filter and sort the curated offline catalog using the full VS Code `@` query parser
/// (`@category`, `@tag`, `@id`, `@ext`, `@sort`, `@popular`, `@recentlyPublished`, `@featured`,
/// quoted phrases, and bare terms).
pub fn search_curated_catalog(query: &str) -> SearchResponse {
    let page = search_curated_catalog_page(query, 0, usize::MAX);
    SearchResponse {
        total_size: page.total_size,
        extensions: page.items,
    }
}

/// Paginated search over the curated offline catalog using lifted `marketplace_query`.
pub fn search_curated_catalog_page(query: &str, offset: usize, size: usize) -> MarketplacePage {
    let parsed = parse_marketplace_query(query);
    let mut matched = filter_and_sort_metadata(curated_catalog(), &parsed);
    let total_size = matched.len();
    let page_items = if offset >= total_size || size == 0 {
        Vec::new()
    } else {
        let end = offset.saturating_add(size).min(total_size);
        matched.drain(offset..end).collect()
    };
    let fetched = page_items.len();
    MarketplacePage {
        items: page_items,
        total_size,
        offset,
        page_size: size,
        has_more: fetched > 0 && offset.saturating_add(fetched) < total_size,
    }
}

/// Apply parsed [`super::marketplace_query::MarketplaceQuery`] directives to any `Vec<ExtensionMetadata>`.
pub fn filter_and_sort_metadata(
    items: Vec<ExtensionMetadata>,
    parsed: &super::marketplace_query::MarketplaceQuery,
) -> Vec<ExtensionMetadata> {
    let has_flag = |name: &str| parsed.flags.iter().any(|f| f == name);
    let featured_only = has_flag("featured");
    let popular_flag = has_flag("popular");
    let recent_flag = has_flag("recentlyPublished");

    let mut filtered: Vec<ExtensionMetadata> = items
        .into_iter()
        .filter(|ext| {
            let id_low = ext.id().to_ascii_lowercase();
            if !parsed.ids.is_empty() && !parsed.ids.contains(&id_low) {
                return false;
            }
            if !parsed.categories.is_empty() {
                let matches_cat = parsed.categories.iter().all(|wanted| {
                    let wl = wanted.to_ascii_lowercase();
                    ext.categories
                        .iter()
                        .any(|c| c.to_ascii_lowercase().contains(&wl))
                });
                if !matches_cat {
                    return false;
                }
            }
            if !parsed.tags.is_empty() {
                let matches_tags = parsed.tags.iter().all(|wanted| {
                    ext.tags.iter().any(|t| t.eq_ignore_ascii_case(wanted))
                        || ext
                            .categories
                            .iter()
                            .any(|c| c.to_ascii_lowercase().contains(wanted))
                });
                if !matches_tags {
                    return false;
                }
            }
            if !parsed.extensions.is_empty() {
                let matches_ext = parsed.extensions.iter().any(|file_ext| {
                    map_file_extension_to_recommendations(file_ext)
                        .iter()
                        .any(|rec| rec.eq_ignore_ascii_case(&id_low))
                        || ext.tags.iter().any(|t| t.eq_ignore_ascii_case(file_ext))
                });
                if !matches_ext {
                    return false;
                }
            }
            if featured_only
                && !ext.verified
                && !ext.tags.iter().any(|t| t.eq_ignore_ascii_case("featured"))
            {
                return false;
            }
            if !parsed.terms.is_empty() {
                let disp = ext
                    .display_name
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let desc = ext
                    .description
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let ns = ext.namespace.to_ascii_lowercase();
                let nm = ext.name.to_ascii_lowercase();
                let all_terms_match = parsed.terms.iter().all(|term| {
                    let tl = term.to_ascii_lowercase();
                    id_low.contains(&tl)
                        || ns.contains(&tl)
                        || nm.contains(&tl)
                        || disp.contains(&tl)
                        || desc.contains(&tl)
                        || ext.tags.iter().any(|t| t.to_ascii_lowercase().contains(&tl))
                });
                if !all_terms_match {
                    return false;
                }
            }
            true
        })
        .collect();

    let effective_sort = parsed.sort_by.as_deref().or(if popular_flag {
        Some("installs")
    } else if recent_flag {
        Some("publishedDate")
    } else {
        None
    });

    match effective_sort {
        Some("installs") => {
            filtered.sort_by_key(|a| std::cmp::Reverse(a.download_count.unwrap_or(0)));
        }
        Some("rating") => {
            filtered.sort_by(|a, b| {
                b.average_rating
                    .unwrap_or(0.0)
                    .partial_cmp(&a.average_rating.unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.download_count.unwrap_or(0).cmp(&a.download_count.unwrap_or(0)))
            });
        }
        Some("name") => {
            filtered.sort_by(|a, b| {
                let an = a
                    .display_name
                    .as_deref()
                    .unwrap_or(&a.name)
                    .to_ascii_lowercase();
                let bn = b
                    .display_name
                    .as_deref()
                    .unwrap_or(&b.name)
                    .to_ascii_lowercase();
                an.cmp(&bn).then_with(|| a.id().cmp(&b.id()))
            });
        }
        Some("publishedDate" | "updatedDate") => {
            filtered.sort_by(|a, b| {
                b.timestamp
                    .as_deref()
                    .unwrap_or("")
                    .cmp(a.timestamp.as_deref().unwrap_or(""))
                    .then_with(|| b.download_count.unwrap_or(0).cmp(&a.download_count.unwrap_or(0)))
            });
        }
        _ => {}
    }

    filtered
}

/// Validate that a curated entry contains a real Open VSX namespace/name, strict SemVer 2.0
/// version, consistent download URL, and required display metadata.
pub fn validate_curated_entry(meta: &ExtensionMetadata) -> Result<(), String> {
    if meta.namespace.trim().is_empty() || meta.name.trim().is_empty() {
        return Err(format!("Empty namespace/name on entry '{}'", meta.id()));
    }
    if meta.id().eq_ignore_ascii_case("ms-vscode.cpptools") {
        return Err("ms-vscode.cpptools is proprietary and unavailable on Open VSX".to_string());
    }
    if parse_semver(&meta.version).is_none() {
        return Err(format!(
            "Entry '{}' has invalid SemVer 2.0 version '{}'",
            meta.id(),
            meta.version
        ));
    }
    let expected_url = format!(
        "https://open-vsx.org/api/{}/{}/{}/file/{}.{}-{}.vsix",
        meta.namespace, meta.name, meta.version, meta.namespace, meta.name, meta.version
    );
    if meta.download_url.as_deref() != Some(expected_url.as_str()) {
        return Err(format!(
            "Entry '{}' download_url mismatch: expected '{}', got '{:?}'",
            meta.id(),
            expected_url,
            meta.download_url
        ));
    }
    if meta
        .display_name
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
        || meta
            .description
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        || meta.categories.is_empty()
    {
        return Err(format!("Entry '{}' is missing display metadata", meta.id()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_curated_catalog_entries_are_all_valid_open_vsx_and_no_cpptools() {
        let catalog = curated_catalog();
        assert_eq!(catalog.len(), 14);
        assert!(
            !catalog
                .iter()
                .any(|m| m.id().eq_ignore_ascii_case("ms-vscode.cpptools")),
            "broken ms-vscode.cpptools entry must be replaced"
        );
        assert!(catalog
            .iter()
            .any(|m| m.id() == "llvm-vs-code-extensions.vscode-clangd"));
        for entry in &catalog {
            validate_curated_entry(entry).unwrap();
        }
    }

    #[test]
    fn test_curated_catalog_query_tags_sort_and_pagination() {
        let by_ext = search_curated_catalog("@ext:.cpp");
        assert_eq!(by_ext.extensions.len(), 1);
        assert_eq!(
            by_ext.extensions[0].id(),
            "llvm-vs-code-extensions.vscode-clangd"
        );

        let by_id = search_curated_catalog("@id:rust-lang.rust-analyzer");
        assert_eq!(by_id.extensions.len(), 1);
        assert_eq!(by_id.extensions[0].name, "rust-analyzer");

        let by_tag = search_curated_catalog("@tag:eslint");
        assert_eq!(by_tag.extensions.len(), 1);

        let sorted_name = search_curated_catalog("@sort:name");
        assert_eq!(sorted_name.extensions[0].name, "vscode-clangd");

        let p1 = search_curated_catalog_page("@popular", 0, 5);
        assert_eq!(p1.items.len(), 5);
        assert_eq!(p1.total_size, 14);
        assert!(p1.has_more);
        assert_eq!(p1.items[0].id(), "ms-python.python");

        let p3 = search_curated_catalog_page("@popular", 10, 5);
        assert_eq!(p3.items.len(), 4);
        assert!(!p3.has_more);
    }
}
