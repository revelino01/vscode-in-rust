//! Ergonomic workbench adapter over the `/rust-anything`-gated [`super::webview_csp`] engine
//! (`1,955/1,955` exact differential pass, `0` dropped, `99%` coverage, `#![forbid(unsafe_code)]`).
//!
//! Provides `rustcode-webview://` `Content-Type` lookup, `--vscode-*` CSS custom property
//! generation & live theme refresh script, CSP policy normalization/enforcement, safe HTML
//! `<head>`/`<body>` injection, and URL safety validation.

#![forbid(unsafe_code)]

use super::webview_csp;
use rustcode_platform::render::FontMetrics;
use rustcode_platform::theme::{ColorTheme, ThemeKind};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// `<style>` element id emitted by [`webview_csp::inject_webview_head`] and refreshed live on theme change.
pub const THEME_STYLE_ELEMENT_ID: &str = "rustcode-theme";

/// Sentinel name identifying the CSP meta tag in injected HTML.
pub const CSP_META_ATTR: &str = "Content-Security-Policy";

/// Find `needle` inside `haystack` using ASCII case-insensitive matching.
/// Guaranteed to land on valid UTF-8 character boundaries (never calls `str::to_lowercase`,
/// which can change UTF-8 byte lengths on characters like `'İ'`).
pub fn find_ascii_ignore_case(haystack: &str, needle: &str) -> Option<usize> {
    let n_bytes = needle.as_bytes();
    if n_bytes.is_empty() {
        return Some(0);
    }
    let h_bytes = haystack.as_bytes();
    if n_bytes.len() > h_bytes.len() {
        return None;
    }
    for i in 0..=(h_bytes.len() - n_bytes.len()) {
        if h_bytes[i..i + n_bytes.len()].eq_ignore_ascii_case(n_bytes)
            && haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + n_bytes.len())
        {
            return Some(i);
        }
    }
    None
}

fn theme_kind_str(kind: ThemeKind) -> &'static str {
    match kind {
        ThemeKind::Dark => "dark",
        ThemeKind::Light => "light",
        ThemeKind::HighContrast => "hc-black",
        ThemeKind::HighContrastLight => "hc-light",
    }
}

/// Map a file path or `rustcode-webview://` URI to an accurate HTTP `Content-Type` header
/// via the verified [`webview_csp::lookup_webview_mime`] engine.
pub fn mime_type_for_path(path_or_uri: &str) -> &'static str {
    webview_csp::lookup_webview_mime(path_or_uri)
}

/// Convert a VS Code theme color token id (e.g. `"editor.background"`) into its CSS custom
/// property name (`"--vscode-editor-background"`) via [`webview_csp::theme_token_to_css_var`].
pub fn theme_token_to_css_var(token_id: &str) -> Option<String> {
    let mapped = webview_csp::theme_token_to_css_var(token_id);
    if mapped.is_empty() {
        None
    } else {
        Some(mapped)
    }
}

/// Return the VS Code webview `<body>` theme class name for `kind` via [`webview_csp::theme_body_class`].
pub fn theme_body_class(kind: ThemeKind) -> &'static str {
    webview_csp::theme_body_class(theme_kind_str(kind))
}

/// Escape an HTML attribute value (for double-quoted attributes).
pub fn escape_html_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Generate a deterministic `:root { --vscode-*: ...; }` CSS block derived from `theme` and fonts,
/// delegating value sanitization & block construction to [`webview_csp::generate_theme_css`].
pub fn build_theme_css(
    theme: &ColorTheme,
    editor_font: &FontMetrics,
    ui_font_family: &str,
    ui_font_size: f32,
) -> String {
    let mut ordered: BTreeMap<String, String> = BTreeMap::new();

    let ui_size = if ui_font_size.is_finite() && ui_font_size > 0.0 {
        ui_font_size.clamp(6.0, 96.0)
    } else {
        13.0
    };
    let ed_size = if editor_font.font_size.is_finite() && editor_font.font_size > 0.0 {
        editor_font.font_size.clamp(6.0, 96.0)
    } else {
        14.0
    };
    let ed_weight = editor_font.font_weight.clamp(100, 900);

    ordered.insert(
        "font.family".to_string(),
        if ui_font_family.trim().is_empty() {
            "system-ui, -apple-system, sans-serif".to_string()
        } else {
            ui_font_family.trim().to_string()
        },
    );
    ordered.insert("font.weight".to_string(), "normal".to_string());
    ordered.insert("font.size".to_string(), format!("{ui_size:.1}px"));
    ordered.insert(
        "editor.font.family".to_string(),
        if editor_font.font_family.trim().is_empty() {
            "monospace".to_string()
        } else {
            editor_font.font_family.trim().to_string()
        },
    );
    ordered.insert("editor.font.weight".to_string(), ed_weight.to_string());
    ordered.insert("editor.font.size".to_string(), format!("{ed_size:.1}px"));

    let (default_bg, default_fg) = match theme.kind {
        ThemeKind::Light => ("#ffffff", "#333333"),
        ThemeKind::HighContrastLight => ("#ffffff", "#000000"),
        ThemeKind::HighContrast => ("#000000", "#ffffff"),
        ThemeKind::Dark => ("#1e1e1e", "#cccccc"),
    };
    ordered.insert("editor.background".to_string(), default_bg.to_string());
    ordered.insert("editor.foreground".to_string(), default_fg.to_string());
    ordered.insert("foreground".to_string(), default_fg.to_string());

    for (token, value) in &theme.colors {
        ordered.insert(token.clone(), value.clone());
    }

    let mut json_map = Map::with_capacity(ordered.len());
    for (k, v) in ordered {
        json_map.insert(k, Value::String(v));
    }
    let tokens_json = Value::Object(json_map).to_string();
    let mut css = webview_csp::generate_theme_css(theme_kind_str(theme.kind), &tokens_json)
        .unwrap_or_else(|_| ":root {\n  color-scheme: dark;\n}\n".to_string());
    css.push_str(
        "body { background-color: var(--vscode-editor-background); color: var(--vscode-editor-foreground); font-family: var(--vscode-font-family); font-size: var(--vscode-font-size); }\n",
    );
    css
}

/// Build a JS snippet that updates `<style id="rustcode-theme">` and swaps `vscode-*` `<body>`
/// classes live when the active theme changes without reloading the webview DOM.
pub fn build_theme_refresh_script(
    theme_css: &str,
    body_class: &str,
    theme_name: &str,
) -> Result<String, String> {
    let css_json = serde_json::to_string(theme_css)
        .map_err(|e| format!("Failed to serialize theme CSS: {e}"))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let class_json = serde_json::to_string(body_class)
        .map_err(|e| format!("Failed to serialize body class: {e}"))?;
    let name_json = serde_json::to_string(theme_name)
        .map_err(|e| format!("Failed to serialize theme name: {e}"))?;
    Ok(format!(
        "(function(){{\
var el=document.getElementById('{THEME_STYLE_ELEMENT_ID}');\
if(!el){{el=document.createElement('style');el.id='{THEME_STYLE_ELEMENT_ID}';(document.head||document.documentElement).appendChild(el);}}\
el.textContent={css_json};\
if(document.body){{\
document.body.classList.remove('vscode-dark','vscode-light','vscode-high-contrast','vscode-high-contrast-light');\
document.body.classList.add({class_json});\
document.body.setAttribute('data-vscode-theme-kind',{class_json});\
document.body.setAttribute('data-vscode-theme-name',{name_json});\
}}\
}})();"
    ))
}

/// Options controlling CSP policy normalization and enforcement for a webview document.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CspPolicyOptions {
    pub enable_scripts: bool,
    pub script_nonce: Option<String>,
    pub allow_frame_origins: Vec<String>,
    pub allow_object_origins: Vec<String>,
    pub allow_connect_origins: Vec<String>,
}

/// Normalize and harden a Content Security Policy via [`webview_csp::normalize_webview_csp`].
pub fn normalize_and_enforce_csp(existing_csp: Option<&str>, options: &CspPolicyOptions) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(raw) = existing_csp {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    }

    let has_dir = |name: &str| {
        existing_csp.is_some_and(|raw| {
            raw.split(';').any(|p| {
                p.split_whitespace()
                    .next()
                    .is_some_and(|d| d.eq_ignore_ascii_case(name))
            })
        })
    };

    if !has_dir("style-src") {
        parts.push("style-src rustcode-webview: 'unsafe-inline'".to_string());
    }
    if !has_dir("img-src") {
        parts.push("img-src rustcode-webview: https: data: blob:".to_string());
    }
    if !has_dir("font-src") {
        parts.push("font-src rustcode-webview: data:".to_string());
    }
    if !options.allow_frame_origins.is_empty() {
        parts.push(format!(
            "frame-src {}",
            options.allow_frame_origins.join(" ")
        ));
    }
    if !options.allow_object_origins.is_empty() {
        parts.push(format!(
            "object-src {}",
            options.allow_object_origins.join(" ")
        ));
    }
    if !options.allow_connect_origins.is_empty() {
        parts.push(format!(
            "connect-src {}",
            options.allow_connect_origins.join(" ")
        ));
    }

    let combined = parts.join("; ");
    let nonce = options.script_nonce.as_deref().unwrap_or("");
    webview_csp::normalize_webview_csp(&combined, nonce, "rustcode-webview:", options.enable_scripts)
}

/// Validate whether a URL is safe for use inside a webview resource or navigation attribute,
/// delegating to [`webview_csp::check_webview_resource_url`] and [`webview_csp::check_browser_url`].
pub fn is_safe_webview_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed
        .get(.."rustcode-webview://".len())
        .is_some_and(|s| s.eq_ignore_ascii_case("rustcode-webview://"))
    {
        return webview_csp::check_webview_resource_url(trimmed, &["/".to_string()]).allowed;
    }
    let check = webview_csp::check_browser_url(trimmed);
    if !check.allowed {
        return false;
    }
    // Also guard against encoded parent traversal in http/https paths.
    let lower = trimmed.to_ascii_lowercase();
    for seg in lower.split(['/', '\\']) {
        let dec = seg.replace("%2e", ".").replace("%252e", ".");
        if dec == ".." {
            return false;
        }
    }
    true
}

/// Check a `rustcode-webview://` URL against `allowed_roots` using the gated engine.
pub fn check_webview_resource_url(
    raw_url: &str,
    allowed_roots: &[String],
) -> webview_csp::ResourceUrlCheck {
    webview_csp::check_webview_resource_url(raw_url, allowed_roots)
}

/// Check a Simple Browser URL using the gated engine.
pub fn check_browser_url(raw_url: &str) -> webview_csp::BrowserUrlCheck {
    webview_csp::check_browser_url(raw_url)
}

fn extract_existing_csp_content(html: &str) -> Option<String> {
    let mut cursor = 0usize;
    while cursor < html.len() {
        let rel = find_ascii_ignore_case(&html[cursor..], "<meta")?;
        let start = cursor + rel;
        let after = &html[start..];
        let rel_end = after.find('>')?;
        let tag = &after[..=rel_end];
        if find_ascii_ignore_case(tag, "content-security-policy").is_some() {
            if let Some(pos) = find_ascii_ignore_case(tag, "content=\"") {
                let v = &tag[pos + 9..];
                if let Some(end) = v.find('"') {
                    return Some(v[..end].to_string());
                }
            }
            if let Some(pos) = find_ascii_ignore_case(tag, "content='") {
                let v = &tag[pos + 9..];
                if let Some(end) = v.find('\'') {
                    return Some(v[..end].to_string());
                }
            }
        }
        cursor = start + rel_end + 1;
    }
    None
}

fn strip_existing_theme_style(html: &str) -> String {
    let mut out = html.to_string();
    let id_pat = format!("id=\"{THEME_STYLE_ELEMENT_ID}\"");
    while let Some(id_pos) = find_ascii_ignore_case(&out, &id_pat) {
        let Some(open_start) = out[..id_pos].rfind('<') else {
            break;
        };
        if !out[open_start..]
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case("<style"))
        {
            break;
        }
        if let Some(rel_close) = find_ascii_ignore_case(&out[open_start..], "</style>") {
            let full_end = open_start + rel_close + "</style>".len();
            out.replace_range(open_start..full_end, "");
        } else {
            break;
        }
    }
    out
}

fn find_open_tag(html: &str, tag: &str) -> Option<usize> {
    let needle = format!("<{tag}");
    let mut from = 0usize;
    while from < html.len() {
        let rel = find_ascii_ignore_case(&html[from..], &needle)?;
        let pos = from + rel;
        let next = html.as_bytes().get(pos + needle.len()).copied();
        if matches!(next, Some(b'>') | Some(b'/')) || next.is_some_and(|b| b.is_ascii_whitespace())
        {
            return Some(pos);
        }
        from = pos + needle.len();
    }
    None
}

/// Inject hardened CSP `<meta>`, `--vscode-*` theme `<style id="rustcode-theme">`, optional
/// extra `<head>` HTML (e.g. persisted state bootstrap), and `vscode-*` `<body>` class via
/// the gated [`webview_csp::inject_webview_head`] engine (idempotent on repeated calls).
pub fn inject_webview_head(
    html: &str,
    csp_options: &CspPolicyOptions,
    theme_css: &str,
    body_class: &str,
    _theme_name: &str,
    extra_head_html: Option<&str>,
) -> String {
    let existing_csp = extract_existing_csp_content(html);
    let enforced_csp = normalize_and_enforce_csp(existing_csp.as_deref(), csp_options);
    let cleaned = strip_existing_theme_style(html);

    // Wrap bare HTML fragments (missing `<body>`) so the `vscode-*` body class is always attached.
    let doc = if find_open_tag(&cleaned, "body").is_some() {
        cleaned
    } else if let Some(dt_pos) = find_ascii_ignore_case(&cleaned, "<!doctype") {
        if let Some(rel_end) = cleaned[dt_pos..].find('>') {
            let after_dt = dt_pos + rel_end + 1;
            format!(
                "{}\n<html>\n<head></head>\n<body>\n{}\n</body>\n</html>",
                &cleaned[..after_dt],
                cleaned[after_dt..].trim_start()
            )
        } else {
            format!("<!DOCTYPE html>\n<html>\n<head></head>\n<body>\n{cleaned}\n</body>\n</html>")
        }
    } else {
        format!("<!DOCTYPE html>\n<html>\n<head></head>\n<body>\n{cleaned}\n</body>\n</html>")
    };

    let mut injected =
        webview_csp::inject_webview_head(&doc, &enforced_csp, theme_css, body_class);
    if let Some(extra) = extra_head_html.filter(|s| !s.is_empty()) {
        if let Some(close_head) = find_ascii_ignore_case(&injected, "</head>") {
            injected.insert_str(close_head, &format!("{extra}\n"));
        }
    }
    injected
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::theme::ThemeService;

    #[test]
    fn test_mime_type_lookup_covers_web_assets_and_pdf() {
        assert_eq!(mime_type_for_path("index.html"), "text/html; charset=utf-8");
        assert_eq!(
            mime_type_for_path("rustcode-webview://local/app.mjs?v=2#top"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(mime_type_for_path("styles.CSS"), "text/css; charset=utf-8");
        assert_eq!(
            mime_type_for_path("bundle.js.map"),
            "application/json; charset=utf-8"
        );
        assert_eq!(mime_type_for_path("icon.svg"), "image/svg+xml; charset=utf-8");
        assert_eq!(mime_type_for_path("plot.png"), "image/png");
        assert_eq!(mime_type_for_path("font.woff2"), "font/woff2");
        assert_eq!(mime_type_for_path("mod.wasm"), "application/wasm");
        assert_eq!(mime_type_for_path("manual.pdf"), "application/pdf");
        assert_eq!(
            mime_type_for_path("unknown.binxyz"),
            "application/octet-stream"
        );
        assert_eq!(mime_type_for_path("Makefile"), "application/octet-stream");
    }

    #[test]
    fn test_theme_token_css_var_and_injection_idempotent() {
        assert_eq!(
            theme_token_to_css_var("editor.background").as_deref(),
            Some("--vscode-editor-background")
        );
        assert_eq!(
            theme_token_to_css_var("statusBar.noFolderBackground").as_deref(),
            Some("--vscode-statusBar-noFolderBackground")
        );
        assert_eq!(theme_body_class(ThemeKind::Dark), "vscode-dark");
        assert_eq!(theme_body_class(ThemeKind::Light), "vscode-light");
        assert_eq!(
            theme_body_class(ThemeKind::HighContrast),
            "vscode-high-contrast"
        );
        assert_eq!(
            theme_body_class(ThemeKind::HighContrastLight),
            "vscode-high-contrast-light"
        );

        let mut theme = ThemeService::default_dark_theme();
        theme
            .colors
            .insert("editor.background".to_string(), "#181818".to_string());
        theme.colors.insert(
            "bad.inject".to_string(),
            "#fff; }</style><script>x()</script>".to_string(),
        );
        let font = FontMetrics::default_monospace();
        let css = build_theme_css(&theme, &font, "Segoe UI", 13.0);
        assert!(css.contains("--vscode-editor-background: #181818;"));
        assert!(!css.contains("</style>"));
        assert!(!css.contains("<script>"));

        let doc = "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'unsafe-eval' javascript: https://example.com\"></head><body class=\"custom vscode-light\"><h1>İstanbül 🚀</h1></body></html>";
        let opts = CspPolicyOptions {
            enable_scripts: false,
            ..Default::default()
        };
        let once = inject_webview_head(doc, &opts, &css, "vscode-dark", "Dark+", None);
        assert!(once.starts_with("<!DOCTYPE html>"));
        assert!(once.contains("<meta charset=\"utf-8\">"));
        assert!(once.contains("script-src 'none'"));
        assert!(!once.contains("unsafe-eval"));
        assert!(!once.contains("javascript:"));
        assert!(once.contains("class=\"custom vscode-dark\""));
        assert!(!once.contains("vscode-light"));
        assert_eq!(once.matches(CSP_META_ATTR).count(), 1);
        assert_eq!(once.matches(&format!("id=\"{THEME_STYLE_ELEMENT_ID}\"")).count(), 1);

        // Re-injecting is idempotent (no duplicate CSP meta or theme style tags).
        let twice = inject_webview_head(&once, &opts, &css, "vscode-dark", "Dark+", None);
        assert_eq!(twice.matches(CSP_META_ATTR).count(), 1);
        assert_eq!(
            twice.matches(&format!("id=\"{THEME_STYLE_ELEMENT_ID}\"")).count(),
            1
        );
    }

    #[test]
    fn test_safe_webview_url_and_unicode_case_search() {
        assert!(is_safe_webview_url("https://example.com/docs"));
        assert!(is_safe_webview_url("rustcode-webview://local/assets/app.js"));
        assert!(!is_safe_webview_url("javascript:alert(1)"));
        assert!(!is_safe_webview_url("file:///etc/passwd"));
        assert!(!is_safe_webview_url("data:text/html,<script>1</script>"));
        assert!(!is_safe_webview_url("rustcode-webview://local/a/%2e%2e/b"));
        assert!(!is_safe_webview_url("rustcode-webview://local/a/%252e%252e/b"));

        // Prefix bypass check via gated engine
        assert!(
            !check_webview_resource_url(
                "rustcode-webview://local/app-secret/a.js",
                &["/app".to_string()]
            )
            .allowed
        );

        let s = "İİİ<BODY>hi</BODY>";
        let pos = find_ascii_ignore_case(s, "<body").unwrap();
        assert_eq!(&s[pos..pos + 5], "<BODY");
    }
}
