//! Log-level classification, syntax highlighting (ISO timestamps, severity badges, JSON,
//! `key=value`), and clickable file-link detection (`path:line:col`, `path(line,col)`,
//! Windows `C:\path:line:col`, `file://` URIs) for the Output Panel.

use crate::output_panel::ansi::ParsedAnsiLine;
use regex::Regex;
use rustcode_platform::render::{Rgba, WorkbenchThemeStyles};
use std::sync::OnceLock;

/// Log severity level used for filtering Output Panel records while keeping the raw buffer intact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum OutputLogLevel {
    #[default]
    Trace = 0,
    Debug = 1,
    Info = 2,
    Warning = 3,
    Error = 4,
    Off = 5,
}

impl OutputLogLevel {
    pub const ALL: [Self; 6] = [
        Self::Trace,
        Self::Debug,
        Self::Info,
        Self::Warning,
        Self::Error,
        Self::Off,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Trace => "Trace",
            Self::Debug => "Debug",
            Self::Info => "Info",
            Self::Warning => "Warning",
            Self::Error => "Error",
            Self::Off => "Off",
        }
    }

    pub fn allows(&self, line_level: OutputLogLevel) -> bool {
        if *self == Self::Off {
            return false;
        }
        line_level >= *self
    }

    pub fn next(&self) -> Self {
        match self {
            Self::Trace => Self::Debug,
            Self::Debug => Self::Info,
            Self::Info => Self::Warning,
            Self::Warning => Self::Error,
            Self::Error => Self::Off,
            Self::Off => Self::Trace,
        }
    }
}

/// Detects an explicit log level token on a plain (ANSI-stripped) log line.
pub fn detect_line_log_level(plain: &str) -> Option<OutputLogLevel> {
    static LEVEL_RE: OnceLock<Regex> = OnceLock::new();
    let re = LEVEL_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|\s|\[)(TRACE|DEBUG|INFO|INFORMATION|WARN|WARNING|ERROR|ERR|FATAL|CRITICAL)(?:\]|\s|:|$)",
        )
        .expect("valid log level regex")
    });
    let caps = re.captures(plain)?;
    let token = caps.get(1)?.as_str().to_ascii_uppercase();
    match token.as_str() {
        "TRACE" => Some(OutputLogLevel::Trace),
        "DEBUG" => Some(OutputLogLevel::Debug),
        "INFO" | "INFORMATION" => Some(OutputLogLevel::Info),
        "WARN" | "WARNING" => Some(OutputLogLevel::Warning),
        "ERROR" | "ERR" | "FATAL" | "CRITICAL" => Some(OutputLogLevel::Error),
        _ => None,
    }
}

/// Clickable file location detected in an output line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFileLink {
    /// Inclusive start character offset within the ANSI-stripped plain line.
    pub start_char: usize,
    /// Exclusive end character offset within the ANSI-stripped plain line.
    pub end_char: usize,
    /// Exact matched text slice.
    pub raw: String,
    /// Normalized file path or `file://` target path.
    pub path: String,
    /// Optional 1-based line number.
    pub line: Option<u32>,
    /// Optional 1-based column number.
    pub column: Option<u32>,
    pub is_uri: bool,
}

fn byte_to_char_index(s: &str, byte_idx: usize) -> usize {
    s[..byte_idx.min(s.len())].chars().count()
}

/// Detects clickable file links (`file://...`, Windows `C:\path:line:col`, `path(line,col)`,
/// `path:line:col`, Python `File "path", line N`) within an ANSI-stripped line.
pub fn detect_file_links(plain: &str) -> Vec<OutputFileLink> {
    static FILE_URI_RE: OnceLock<Regex> = OnceLock::new();
    static WIN_PATH_RE: OnceLock<Regex> = OnceLock::new();
    static PAREN_PATH_RE: OnceLock<Regex> = OnceLock::new();
    static COLON_PATH_RE: OnceLock<Regex> = OnceLock::new();

    let uri_re = FILE_URI_RE.get_or_init(|| {
        Regex::new(
            r"file://[^\s<>'\x22\)\]]+",
        )
        .expect("valid file uri regex")
    });
    let win_re = WIN_PATH_RE.get_or_init(|| {
        Regex::new(
            r#"(?:^|[\s(\['"])([A-Za-z]:[\\/][^\s:()<>'"|\[\]]+?\.[A-Za-z0-9_]+)(?::(\d+)(?::(\d+))?|\((\d+)(?:,(\d+))?\))?"#,
        )
        .expect("valid windows path regex")
    });
    let paren_re = PAREN_PATH_RE.get_or_init(|| {
        Regex::new(
            r#"(?:^|[\s\['"])((?:\.{0,2}[\\/])?(?:[^\s:()<>'"|\[\]]+[\\/])*[^\s:()<>'"|\[\]]+\.[A-Za-z0-9_]+)\((\d+)(?:,(\d+))?\)"#,
        )
        .expect("valid paren path regex")
    });
    let colon_re = COLON_PATH_RE.get_or_init(|| {
        Regex::new(
            r#"(?:^|[\s(\['"])((?:\.{0,2}[\\/])?(?:[^\s:()<>'"|\[\]]+[\\/])*[^\s:()<>'"|\[\]]+\.[A-Za-z0-9_]+):(\d+)(?::(\d+))?"#,
        )
        .expect("valid colon path regex")
    });

    let mut links: Vec<OutputFileLink> = Vec::new();
    let mut occupied: Vec<(usize, usize)> = Vec::new();
    let overlaps = |occ: &[(usize, usize)], s: usize, e: usize| -> bool {
        occ.iter().any(|&(os, oe)| s < oe && e > os)
    };

    // 1. `file://` URIs
    for m in uri_re.find_iter(plain) {
        let mut raw = m.as_str();
        while raw.ends_with(['.', ',', ';']) {
            raw = &raw[..raw.len() - 1];
        }
        let byte_start = m.start();
        let byte_end = byte_start + raw.len();
        if overlaps(&occupied, byte_start, byte_end) {
            continue;
        }
        let (uri_base, line, column) = split_uri_location(raw);
        let decoded = rustcode_platform::file_uri_to_path(uri_base)
            .to_string_lossy()
            .into_owned();
        occupied.push((byte_start, byte_end));
        links.push(OutputFileLink {
            start_char: byte_to_char_index(plain, byte_start),
            end_char: byte_to_char_index(plain, byte_end),
            raw: raw.to_string(),
            path: decoded,
            line,
            column,
            is_uri: true,
        });
    }

    // 2. Windows drive-letter paths (`C:\foo\bar.rs:12:5` or `C:\foo\bar.rs(12,5)`)
    for caps in win_re.captures_iter(plain) {
        let Some(path_m) = caps.get(1) else { continue };
        let byte_start = path_m.start();
        let full_m = caps.get(0).unwrap();
        let byte_end = full_m.end();
        if overlaps(&occupied, byte_start, byte_end) {
            continue;
        }
        let line = caps
            .get(2)
            .or_else(|| caps.get(4))
            .and_then(|m| m.as_str().parse::<u32>().ok());
        let column = caps
            .get(3)
            .or_else(|| caps.get(5))
            .and_then(|m| m.as_str().parse::<u32>().ok());
        occupied.push((byte_start, byte_end));
        links.push(OutputFileLink {
            start_char: byte_to_char_index(plain, byte_start),
            end_char: byte_to_char_index(plain, byte_end),
            raw: plain[byte_start..byte_end].to_string(),
            path: path_m.as_str().to_string(),
            line,
            column,
            is_uri: false,
        });
    }

    // 3. `path(line,col)` links (`src/index.ts(12,5)`)
    for caps in paren_re.captures_iter(plain) {
        let Some(path_m) = caps.get(1) else { continue };
        let byte_start = path_m.start();
        let byte_end = caps.get(0).unwrap().end();
        if overlaps(&occupied, byte_start, byte_end) || is_http_prefix(plain, byte_start) {
            continue;
        }
        let line = caps.get(2).and_then(|m| m.as_str().parse::<u32>().ok());
        let column = caps.get(3).and_then(|m| m.as_str().parse::<u32>().ok());
        occupied.push((byte_start, byte_end));
        links.push(OutputFileLink {
            start_char: byte_to_char_index(plain, byte_start),
            end_char: byte_to_char_index(plain, byte_end),
            raw: plain[byte_start..byte_end].to_string(),
            path: path_m.as_str().to_string(),
            line,
            column,
            is_uri: false,
        });
    }

    // 4. `path:line:col` / `path:line` links (`src/main.rs:42:10`)
    for caps in colon_re.captures_iter(plain) {
        let Some(path_m) = caps.get(1) else { continue };
        let path_str = path_m.as_str();
        // Exclude URLs like `https://example.com:8080` or pure numeric versions `1.2:3`
        if path_str.contains("://")
            || path_str
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.')
        {
            continue;
        }
        let byte_start = path_m.start();
        let byte_end = caps.get(0).unwrap().end();
        if overlaps(&occupied, byte_start, byte_end) || is_http_prefix(plain, byte_start) {
            continue;
        }
        let line = caps.get(2).and_then(|m| m.as_str().parse::<u32>().ok());
        let column = caps.get(3).and_then(|m| m.as_str().parse::<u32>().ok());
        occupied.push((byte_start, byte_end));
        links.push(OutputFileLink {
            start_char: byte_to_char_index(plain, byte_start),
            end_char: byte_to_char_index(plain, byte_end),
            raw: plain[byte_start..byte_end].to_string(),
            path: path_str.to_string(),
            line,
            column,
            is_uri: false,
        });
    }

    links.sort_by_key(|l| l.start_char);
    links
}

fn is_http_prefix(plain: &str, byte_start: usize) -> bool {
    let before = &plain[..byte_start];
    before.ends_with("http://") || before.ends_with("https://")
}

fn split_uri_location(raw: &str) -> (&str, Option<u32>, Option<u32>) {
    if let Some((base, frag)) = raw.split_once('#') {
        if let Some(rest) = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l')) {
            if let Some((l, c)) = rest.split_once(['C', 'c', ':', ',']) {
                return (base, l.parse().ok(), c.parse().ok());
            }
            return (base, rest.parse().ok(), None);
        }
    }
    // Check trailing `:line:col` or `:line` after `file://`
    if let Some(after_scheme) = raw.strip_prefix("file://") {
        let parts: Vec<&str> = after_scheme.rsplitn(3, ':').collect();
        if parts.len() == 3 {
            if let (Ok(col), Ok(line)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
                let trim_len = parts[0].len() + parts[1].len() + 2;
                return (&raw[..raw.len() - trim_len], Some(line), Some(col));
            }
        }
        if parts.len() >= 2 {
            if let Ok(line) = parts[0].parse::<u32>() {
                let trim_len = parts[0].len() + 1;
                return (&raw[..raw.len() - trim_len], Some(line), None);
            }
        }
    }
    (raw, None, None)
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputRenderSpan {
    pub text: String,
    pub fg: Rgba,
    pub bg: Option<Rgba>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub char_start: usize,
    pub char_end: usize,
    pub is_link: bool,
}

#[derive(Debug, Clone, Copy)]
struct SyntaxColorRange {
    start_char: usize,
    end_char: usize,
    color: Rgba,
    bold: bool,
    is_link: bool,
}

/// Combines parsed ANSI SGR spans with log syntax highlighting (ISO timestamps, `[INFO]`/`[WARN]`/
/// `[ERROR]`/`[DEBUG]`/`[TRACE]` badges, JSON keys/numbers/booleans, `key=value` pairs) and
/// clickable file links. Explicit ANSI foreground colors take precedence over syntax colors.
pub fn build_highlighted_spans(
    parsed: &ParsedAnsiLine,
    links: &[OutputFileLink],
    hovered_link: Option<&OutputFileLink>,
    theme: &WorkbenchThemeStyles,
) -> Vec<OutputRenderSpan> {
    let total_chars = parsed.plain.chars().count();
    if total_chars == 0 {
        return Vec::new();
    }

    let plain = &parsed.plain;
    let mut syntax_ranges: Vec<SyntaxColorRange> = Vec::new();

    // Timestamps (ISO 8601 + `[HH:MM:SS]`)
    static TS_RE: OnceLock<Regex> = OnceLock::new();
    let ts_re = TS_RE.get_or_init(|| {
        Regex::new(
            r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?\b|\[\d{2}:\d{2}:\d{2}(?:\.\d+)?\]",
        )
        .expect("valid timestamp regex")
    });
    let ts_color = Rgba::rgb(0.42, 0.62, 0.58);
    for m in ts_re.find_iter(plain) {
        syntax_ranges.push(SyntaxColorRange {
            start_char: byte_to_char_index(plain, m.start()),
            end_char: byte_to_char_index(plain, m.end()),
            color: ts_color,
            bold: false,
            is_link: false,
        });
    }

    // Log level badges
    static BADGE_RE: OnceLock<Regex> = OnceLock::new();
    let badge_re = BADGE_RE.get_or_init(|| {
        Regex::new(r"(?i)\[(TRACE|DEBUG|INFO|WARN|WARNING|ERROR|FATAL|CRITICAL)\]|\b(TRACE|DEBUG|INFO|WARN|WARNING|ERROR|FATAL|CRITICAL)\b")
            .expect("valid badge regex")
    });
    for caps in badge_re.captures_iter(plain) {
        let m = caps.get(0).unwrap();
        let word = caps
            .get(1)
            .or_else(|| caps.get(2))
            .map(|g| g.as_str().to_ascii_uppercase())
            .unwrap_or_default();
        let color = match word.as_str() {
            "ERROR" | "FATAL" | "CRITICAL" => theme.editor_error_foreground,
            "WARN" | "WARNING" => theme.editor_warning_foreground,
            "INFO" => theme.editor_info_foreground,
            "DEBUG" => Rgba::rgb(0.55, 0.72, 0.95),
            _ => theme.tab_inactive_fg,
        };
        syntax_ranges.push(SyntaxColorRange {
            start_char: byte_to_char_index(plain, m.start()),
            end_char: byte_to_char_index(plain, m.end()),
            color,
            bold: true,
            is_link: false,
        });
    }

    // JSON keys `"key":` & `key=value` pairs
    static JSON_KEY_RE: OnceLock<Regex> = OnceLock::new();
    let jk_re = JSON_KEY_RE.get_or_init(|| {
        Regex::new(r#""([A-Za-z0-9_.-]+)"\s*:"#).expect("valid json key regex")
    });
    let key_color = Rgba::rgb(0.61, 0.86, 0.99);
    for caps in jk_re.captures_iter(plain) {
        let m = caps.get(0).unwrap();
        let end = plain[..m.end()]
            .rfind(':')
            .unwrap_or(m.end());
        syntax_ranges.push(SyntaxColorRange {
            start_char: byte_to_char_index(plain, m.start()),
            end_char: byte_to_char_index(plain, end),
            color: key_color,
            bold: false,
            is_link: false,
        });
    }

    static KV_RE: OnceLock<Regex> = OnceLock::new();
    let kv_re = KV_RE.get_or_init(|| {
        Regex::new(r#"(?:^|\s)([A-Za-z_][A-Za-z0-9_.-]*)=("(?:[^"\\]|\\.)*"|[^\s,}\]]+)"#)
            .expect("valid kv regex")
    });
    let val_color = Rgba::rgb(0.81, 0.57, 0.47);
    for caps in kv_re.captures_iter(plain) {
        if let Some(k) = caps.get(1) {
            syntax_ranges.push(SyntaxColorRange {
                start_char: byte_to_char_index(plain, k.start()),
                end_char: byte_to_char_index(plain, k.end()),
                color: key_color,
                bold: false,
                is_link: false,
            });
        }
        if let Some(v) = caps.get(2) {
            syntax_ranges.push(SyntaxColorRange {
                start_char: byte_to_char_index(plain, v.start()),
                end_char: byte_to_char_index(plain, v.end()),
                color: val_color,
                bold: false,
                is_link: false,
            });
        }
    }

    // File links override syntax highlighting color and underline on hover (or subtly always).
    let link_color = Rgba::rgb(0.30, 0.62, 0.96);
    let hover_color = Rgba::rgb(0.46, 0.76, 1.0);
    for link in links {
        let is_hovered = hovered_link
            .is_some_and(|h| h.start_char == link.start_char && h.end_char == link.end_char);
        syntax_ranges.push(SyntaxColorRange {
            start_char: link.start_char,
            end_char: link.end_char,
            color: if is_hovered { hover_color } else { link_color },
            bold: false,
            is_link: true,
        });
    }

    // Build per-char style table merged from ANSI spans and syntax ranges, then run-length encode.
    #[derive(Clone, Copy, PartialEq)]
    struct CharStyle {
        fg: Rgba,
        bg: Option<Rgba>,
        bold: bool,
        italic: bool,
        underline: bool,
        strikethrough: bool,
        is_link: bool,
        explicit_ansi_fg: bool,
    }

    let mut styles = vec![
        CharStyle {
            fg: theme.editor_foreground,
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            is_link: false,
            explicit_ansi_fg: false,
        };
        total_chars
    ];

    let mut pos = 0usize;
    for span in &parsed.spans {
        let len = span.text.chars().count();
        let (fg_opt, bg_opt) = if span.style.inverse {
            (
                Some(span.style.bg.unwrap_or(theme.panel_bg)),
                Some(span.style.fg.unwrap_or(theme.editor_foreground)),
            )
        } else {
            (span.style.fg, span.style.bg)
        };
        let mut fg = fg_opt.unwrap_or(theme.editor_foreground);
        if span.style.dim {
            fg = fg.with_alpha((fg.a * 0.65).clamp(0.2, 1.0));
        }
        let end = (pos + len).min(total_chars);
        for st in &mut styles[pos..end] {
            st.fg = fg;
            st.bg = bg_opt;
            st.bold = span.style.bold;
            st.italic = span.style.italic;
            st.underline = span.style.underline;
            st.strikethrough = span.style.strikethrough;
            st.explicit_ansi_fg = fg_opt.is_some();
        }
        pos = end;
    }

    for r in syntax_ranges {
        let s = r.start_char.min(total_chars);
        let e = r.end_char.min(total_chars);
        for st in &mut styles[s..e] {
            if r.is_link {
                st.is_link = true;
                st.underline = true;
                if !st.explicit_ansi_fg {
                    st.fg = r.color;
                }
            } else if !st.explicit_ansi_fg && !st.is_link {
                st.fg = r.color;
                if r.bold {
                    st.bold = true;
                }
            }
        }
    }

    let chars: Vec<char> = plain.chars().collect();
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < total_chars {
        let st = styles[start];
        let mut end = start + 1;
        while end < total_chars && styles[end] == st {
            end += 1;
        }
        let text: String = chars[start..end].iter().collect();
        out.push(OutputRenderSpan {
            text,
            fg: st.fg,
            bg: st.bg,
            bold: st.bold,
            italic: st.italic,
            underline: st.underline,
            strikethrough: st.strikethrough,
            char_start: start,
            char_end: end,
            is_link: st.is_link,
        });
        start = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_log_level_detection_and_ordering() {
        assert_eq!(
            detect_line_log_level("2026-12-05T10:00:00Z [TRACE] enter"),
            Some(OutputLogLevel::Trace)
        );
        assert_eq!(
            detect_line_log_level("[DEBUG] key=val"),
            Some(OutputLogLevel::Debug)
        );
        assert_eq!(
            detect_line_log_level("INFO: server listening"),
            Some(OutputLogLevel::Info)
        );
        assert_eq!(
            detect_line_log_level("[WARN] deprecated option"),
            Some(OutputLogLevel::Warning)
        );
        assert_eq!(
            detect_line_log_level("[ERROR] crash"),
            Some(OutputLogLevel::Error)
        );
        assert!(OutputLogLevel::Warning.allows(OutputLogLevel::Error));
        assert!(!OutputLogLevel::Warning.allows(OutputLogLevel::Info));
        assert!(!OutputLogLevel::Off.allows(OutputLogLevel::Error));
    }

    #[test]
    fn test_file_link_detection_all_formats() {
        let line = r"See src/main.rs:42:10, src/app.ts(12,5), C:\work\demo.rs:7:2, and file:///repo/lib.rs:9:3 (not https://example.com:8080)";
        let links = detect_file_links(line);
        assert_eq!(links.len(), 4, "links={links:?}");
        assert_eq!(links[0].path, "src/main.rs");
        assert_eq!((links[0].line, links[0].column), (Some(42), Some(10)));
        assert_eq!(links[1].path, "src/app.ts");
        assert_eq!((links[1].line, links[1].column), (Some(12), Some(5)));
        assert_eq!(links[2].path, r"C:\work\demo.rs");
        assert_eq!((links[2].line, links[2].column), (Some(7), Some(2)));
        assert!(links[3].is_uri);
        assert_eq!((links[3].line, links[3].column), (Some(9), Some(3)));
    }
}
