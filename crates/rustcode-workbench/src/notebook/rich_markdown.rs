//! Rich notebook Markdown pre-processing and rendering:
//! - Resolves nbformat v4 `attachment:<name>` references to inline `data:<mime>;base64,...`
//!   URIs so Phase 3's `render_markdown` renders embedded cell attachments directly on GPU.
//! - Renders inline `$...$` and display `$$...$$` LaTeX math into clean Unicode math symbols
//!   & styled display-math cards (respecting code spans, fenced blocks, and escaped `\$`).
//! - Parses and renders `mermaid` fenced blocks (flowchart/graph TD/LR/BT/RL,
//!   sequenceDiagram, and diagram fallback cards) to crisp XML-escaped SVG rasterized via
//!   `rustcode_platform::render::rasterize_svg` into GPU `ImageQuad`s.

use super::renderer::{fit_image_size, DecodedImageCache};
use super::value_to_plain_text;
use rustcode_platform::render::{
    measure_markdown, render_markdown, Edges, FontMetrics, GlyphRun, ImageQuad,
    MarkdownRenderOptions, Point, Quad, Rect, Scene, WorkbenchThemeStyles,
};
use serde_json::Value;
use std::collections::HashMap;

/// nbformat v4 cell `attachments` dictionary: `filename -> { mime_type -> base64_or_lines }`.
pub type CellAttachments = HashMap<String, HashMap<String, Value>>;

/// Replace `attachment:<name>` references inside Markdown (`![alt](attachment:foo.png)`)
/// and inline HTML (`src="attachment:foo.png"`) with `data:<mime>;base64,<payload>`.
pub fn resolve_markdown_attachments(markdown: &str, attachments: &CellAttachments) -> String {
    if attachments.is_empty() || !markdown.contains("attachment:") {
        return markdown.to_string();
    }
    let mut out = String::with_capacity(markdown.len() + 64);
    let mut i = 0usize;
    while i < markdown.len() {
        let rest = &markdown[i..];
        let Some(rel) = rest.find("attachment:") else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..rel]);
        let after_prefix = &rest[rel + "attachment:".len()..];
        let name_len = after_prefix
            .find([')', '"', '\'', '>', ' ', '\t', '\r', '\n'])
            .unwrap_or(after_prefix.len());
        let name = &after_prefix[..name_len];
        if let Some(mime_map) = attachments.get(name) {
            if let Some(data_uri) = pick_attachment_data_uri(mime_map) {
                out.push_str(&data_uri);
                i += rel + "attachment:".len() + name_len;
                continue;
            }
        }
        out.push_str("attachment:");
        out.push_str(name);
        i += rel + "attachment:".len() + name_len;
    }
    out
}

fn pick_attachment_data_uri(mime_map: &HashMap<String, Value>) -> Option<String> {
    let preferred = [
        "image/png",
        "image/svg+xml",
        "image/jpeg",
        "image/gif",
        "image/webp",
    ];
    let chosen_mime = preferred
        .iter()
        .find(|m| mime_map.contains_key(**m))
        .copied()
        .or_else(|| {
            mime_map
                .keys()
                .find(|k| {
                    k.to_ascii_lowercase().starts_with("image/")
                        && k.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'+' | b'-' | b'.'))
                })
                .map(String::as_str)
        })?;
    let raw_val = mime_map.get(chosen_mime)?;
    let cleaned_b64: String = value_to_plain_text(raw_val)
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if cleaned_b64.is_empty() {
        return None;
    }
    Some(format!("data:{chosen_mime};base64,{cleaned_b64}"))
}

// ---------------------------------------------------------------------------
// LaTeX Math -> Unicode Formatter
// ---------------------------------------------------------------------------

fn lookup_latex_symbol(cmd: &str) -> Option<&'static str> {
    match cmd {
        // Lowercase Greek
        "alpha" => Some("α"),
        "beta" => Some("β"),
        "gamma" => Some("γ"),
        "delta" => Some("δ"),
        "epsilon" | "varepsilon" => Some("ε"),
        "zeta" => Some("ζ"),
        "eta" => Some("η"),
        "theta" | "vartheta" => Some("θ"),
        "iota" => Some("ι"),
        "kappa" => Some("κ"),
        "lambda" => Some("λ"),
        "mu" => Some("μ"),
        "nu" => Some("ν"),
        "xi" => Some("ξ"),
        "pi" | "varpi" => Some("π"),
        "rho" | "varrho" => Some("ρ"),
        "sigma" | "varsigma" => Some("σ"),
        "tau" => Some("τ"),
        "upsilon" => Some("υ"),
        "phi" | "varphi" => Some("φ"),
        "chi" => Some("χ"),
        "psi" => Some("ψ"),
        "omega" => Some("ω"),
        // Uppercase Greek
        "Gamma" => Some("Γ"),
        "Delta" => Some("Δ"),
        "Theta" => Some("Θ"),
        "Lambda" => Some("Λ"),
        "Xi" => Some("Ξ"),
        "Pi" => Some("Π"),
        "Sigma" => Some("Σ"),
        "Upsilon" => Some("Υ"),
        "Phi" => Some("Φ"),
        "Psi" => Some("Ψ"),
        "Omega" => Some("Ω"),
        // Operators & relations
        "sum" => Some("∑"),
        "prod" => Some("∏"),
        "coprod" => Some("∐"),
        "int" => Some("∫"),
        "iint" => Some("∬"),
        "iiint" => Some("∭"),
        "oint" => Some("∮"),
        "partial" => Some("∂"),
        "nabla" => Some("∇"),
        "infty" => Some("∞"),
        "pm" => Some("±"),
        "mp" => Some("∓"),
        "times" => Some("×"),
        "div" => Some("÷"),
        "cdot" | "centerdot" => Some("·"),
        "ast" => Some("∗"),
        "star" => Some("⋆"),
        "circ" => Some("∘"),
        "bullet" => Some("•"),
        "leq" | "le" => Some("≤"),
        "geq" | "ge" => Some("≥"),
        "neq" | "ne" => Some("≠"),
        "approx" => Some("≈"),
        "equiv" => Some("≡"),
        "sim" => Some("∼"),
        "simeq" => Some("≃"),
        "cong" => Some("≅"),
        "propto" => Some("∝"),
        "ll" => Some("≪"),
        "gg" => Some("≫"),
        "in" => Some("∈"),
        "notin" => Some("∉"),
        "ni" => Some("∋"),
        "subset" => Some("⊂"),
        "subseteq" => Some("⊆"),
        "supset" => Some("⊃"),
        "supseteq" => Some("⊇"),
        "cup" | "bigcup" => Some("∪"),
        "cap" | "bigcap" => Some("∩"),
        "emptyset" | "varnothing" => Some("∅"),
        "forall" => Some("∀"),
        "exists" => Some("∃"),
        "nexists" => Some("∄"),
        "neg" | "lnot" => Some("¬"),
        "land" | "wedge" => Some("∧"),
        "lor" | "vee" => Some("∨"),
        "oplus" => Some("⊕"),
        "otimes" => Some("⊗"),
        "perp" => Some("⊥"),
        "parallel" => Some("∥"),
        "angle" => Some("∠"),
        "therefore" => Some("∴"),
        "because" => Some("∵"),
        "to" | "rightarrow" => Some("→"),
        "leftarrow" | "gets" => Some("←"),
        "leftrightarrow" => Some("↔"),
        "Rightarrow" | "implies" => Some("⇒"),
        "Leftarrow" => Some("⇐"),
        "Leftrightarrow" | "iff" => Some("⇔"),
        "mapsto" => Some("↦"),
        "uparrow" => Some("↑"),
        "downarrow" => Some("↓"),
        "ldots" | "dots" => Some("…"),
        "cdots" => Some("⋯"),
        "vdots" => Some("⋮"),
        "ddots" => Some("⋱"),
        "prime" => Some("′"),
        "deg" | "degree" => Some("°"),
        "hbar" => Some("ℏ"),
        "ell" => Some("ℓ"),
        "Re" => Some("ℜ"),
        "Im" => Some("ℑ"),
        "aleph" => Some("ℵ"),
        "langle" => Some("⟨"),
        "rangle" => Some("⟩"),
        "lfloor" => Some("⌊"),
        "rfloor" => Some("⌋"),
        "lceil" => Some("⌈"),
        "rceil" => Some("⌉"),
        "quad" => Some("  "),
        "qquad" => Some("    "),
        "left" | "right" | "big" | "Big" | "bigg" | "Bigg" => Some(""),
        _ => None,
    }
}

fn to_superscript_char(c: char) -> Option<char> {
    match c {
        '0' => Some('⁰'),
        '1' => Some('¹'),
        '2' => Some('²'),
        '3' => Some('³'),
        '4' => Some('⁴'),
        '5' => Some('⁵'),
        '6' => Some('⁶'),
        '7' => Some('⁷'),
        '8' => Some('⁸'),
        '9' => Some('⁹'),
        '+' => Some('⁺'),
        '-' => Some('⁻'),
        '=' => Some('⁼'),
        '(' => Some('⁽'),
        ')' => Some('⁾'),
        'n' => Some('ⁿ'),
        'i' => Some('ⁱ'),
        'T' => Some('ᵀ'),
        _ => None,
    }
}

fn to_subscript_char(c: char) -> Option<char> {
    match c {
        '0' => Some('₀'),
        '1' => Some('₁'),
        '2' => Some('₂'),
        '3' => Some('₃'),
        '4' => Some('₄'),
        '5' => Some('₅'),
        '6' => Some('₆'),
        '7' => Some('₇'),
        '8' => Some('₈'),
        '9' => Some('₉'),
        '+' => Some('₊'),
        '-' => Some('₋'),
        '=' => Some('₌'),
        '(' => Some('₍'),
        ')' => Some('₎'),
        'a' => Some('ₐ'),
        'e' => Some('ₑ'),
        'i' => Some('ᵢ'),
        'j' => Some('ⱼ'),
        'k' => Some('ₖ'),
        'n' => Some('ₙ'),
        'x' => Some('ₓ'),
        _ => None,
    }
}

fn to_blackboard_bold(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'R' => 'ℝ',
            'N' => 'ℕ',
            'Z' => 'ℤ',
            'Q' => 'ℚ',
            'C' => 'ℂ',
            'P' => 'ℙ',
            'E' => '𝔼',
            other => other,
        })
        .collect()
}

fn read_braced_group(chars: &[char], i: &mut usize) -> String {
    while *i < chars.len() && chars[*i].is_whitespace() {
        *i += 1;
    }
    if chars.get(*i) != Some(&'{') {
        if let Some(&c) = chars.get(*i) {
            *i += 1;
            return c.to_string();
        }
        return String::new();
    }
    *i += 1;
    let mut depth = 1usize;
    let mut inner = String::new();
    while *i < chars.len() && depth > 0 {
        let c = chars[*i];
        *i += 1;
        if c == '{' {
            depth += 1;
            inner.push(c);
        } else if c == '}' {
            depth -= 1;
            if depth > 0 {
                inner.push(c);
            }
        } else {
            inner.push(c);
        }
    }
    inner
}

const MAX_LATEX_DEPTH: usize = 32;

/// Convert a LaTeX math expression into readable Unicode math typography.
pub fn render_latex_to_unicode(tex: &str) -> String {
    render_latex_to_unicode_depth(tex, 0)
}

fn render_latex_to_unicode_depth(tex: &str, depth: usize) -> String {
    if depth >= MAX_LATEX_DEPTH {
        return tex.trim().to_string();
    }
    let chars: Vec<char> = tex.trim().chars().collect();
    let mut out = String::with_capacity(tex.len());
    let mut i = 0usize;

    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            i += 1;
            if i >= chars.len() {
                break;
            }
            let next = chars[i];
            if !next.is_ascii_alphabetic() {
                match next {
                    ',' | ';' | ':' | ' ' => out.push(' '),
                    '!' => {}
                    '\\' => out.push('\n'),
                    other => out.push(other),
                }
                i += 1;
                continue;
            }
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let cmd: String = chars[start..i].iter().collect();
            match cmd.as_str() {
                "frac" | "dfrac" | "tfrac" => {
                    let num = render_latex_to_unicode_depth(&read_braced_group(&chars, &mut i), depth + 1);
                    let den = render_latex_to_unicode_depth(&read_braced_group(&chars, &mut i), depth + 1);
                    let num_s = if num.contains(' ') || num.contains('+') || num.contains('-') {
                        format!("({num})")
                    } else {
                        num
                    };
                    let den_s = if den.contains(' ') || den.contains('+') || den.contains('-') {
                        format!("({den})")
                    } else {
                        den
                    };
                    out.push_str(&format!("{num_s}/{den_s}"));
                }
                "sqrt" => {
                    // Skip optional `[n]` root degree
                    if chars.get(i) == Some(&'[') {
                        let mut deg = String::new();
                        i += 1;
                        while i < chars.len() && chars[i] != ']' {
                            deg.push(chars[i]);
                            i += 1;
                        }
                        if chars.get(i) == Some(&']') {
                            i += 1;
                        }
                        for dc in deg.chars() {
                            out.push(to_superscript_char(dc).unwrap_or(dc));
                        }
                    }
                    let arg = render_latex_to_unicode_depth(&read_braced_group(&chars, &mut i), depth + 1);
                    out.push('√');
                    if arg.chars().count() > 1 {
                        out.push('(');
                        out.push_str(&arg);
                        out.push(')');
                    } else {
                        out.push_str(&arg);
                    }
                }
                "mathbb" => {
                    let arg = read_braced_group(&chars, &mut i);
                    out.push_str(&to_blackboard_bold(&arg));
                }
                "text" | "mathrm" | "mathbf" | "mathit" | "operatorname" => {
                    let arg = read_braced_group(&chars, &mut i);
                    out.push_str(&arg);
                }
                "hat" => {
                    let arg = render_latex_to_unicode_depth(&read_braced_group(&chars, &mut i), depth + 1);
                    out.push_str(&arg);
                    out.push('\u{0302}');
                }
                "bar" | "overline" => {
                    let arg = render_latex_to_unicode_depth(&read_braced_group(&chars, &mut i), depth + 1);
                    out.push_str(&arg);
                    out.push('\u{0304}');
                }
                "vec" => {
                    let arg = render_latex_to_unicode_depth(&read_braced_group(&chars, &mut i), depth + 1);
                    out.push_str(&arg);
                    out.push('\u{20d7}');
                }
                _ => {
                    if let Some(sym) = lookup_latex_symbol(&cmd) {
                        out.push_str(sym);
                    } else {
                        out.push_str(&cmd);
                    }
                }
            }
        } else if c == '^' {
            i += 1;
            let arg = render_latex_to_unicode_depth(&read_braced_group(&chars, &mut i), depth + 1);
            let mapped: Option<String> = arg.chars().map(to_superscript_char).collect();
            if let Some(sup) = mapped {
                out.push_str(&sup);
            } else {
                out.push('^');
                if arg.chars().count() > 1 {
                    out.push('(');
                    out.push_str(&arg);
                    out.push(')');
                } else {
                    out.push_str(&arg);
                }
            }
        } else if c == '_' {
            i += 1;
            let arg = render_latex_to_unicode_depth(&read_braced_group(&chars, &mut i), depth + 1);
            let mapped: Option<String> = arg.chars().map(to_subscript_char).collect();
            if let Some(sub) = mapped {
                out.push_str(&sub);
            } else {
                out.push('_');
                if arg.chars().count() > 1 {
                    out.push('(');
                    out.push_str(&arg);
                    out.push(')');
                } else {
                    out.push_str(&arg);
                }
            }
        } else if c == '{' || c == '}' {
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// Transform inline `$...$` expressions inside a Markdown chunk without altering inline
/// backtick code spans or escaped `\$` currency signs.
pub fn transform_inline_latex(markdown: &str) -> String {
    if !markdown.contains('$') {
        return markdown.to_string();
    }
    let chars: Vec<char> = markdown.chars().collect();
    let mut out = String::with_capacity(markdown.len());
    let mut i = 0usize;
    let mut in_code_ticks: usize = 0;

    while i < chars.len() {
        let c = chars[i];
        if c == '`' {
            let start = i;
            while i < chars.len() && chars[i] == '`' {
                out.push('`');
                i += 1;
            }
            let count = i - start;
            if in_code_ticks == 0 {
                in_code_ticks = count;
            } else if in_code_ticks == count {
                in_code_ticks = 0;
            }
            continue;
        }
        if in_code_ticks > 0 {
            out.push(c);
            i += 1;
            continue;
        }
        if c == '\\' && chars.get(i + 1) == Some(&'$') {
            out.push('$');
            i += 2;
            continue;
        }
        if c == '$' && chars.get(i + 1) != Some(&'$') {
            // Require non-whitespace right after opening `$` (avoids `$ 5 and $ 10`).
            if let Some(&after) = chars.get(i + 1) {
                if !after.is_whitespace() && after != '$' {
                    let mut j = i + 1;
                    let mut found_end = None;
                    while j < chars.len() {
                        if chars[j] == '\n' {
                            break;
                        }
                        if chars[j] == '\\' && j + 1 < chars.len() {
                            j += 2;
                            continue;
                        }
                        if chars[j] == '$' && chars.get(j + 1) != Some(&'$') {
                            if j > i + 1 && !chars[j - 1].is_whitespace() {
                                found_end = Some(j);
                            }
                            break;
                        }
                        j += 1;
                    }
                    if let Some(end) = found_end {
                        let tex: String = chars[i + 1..end].iter().collect();
                        let rendered = render_latex_to_unicode(&tex);
                        out.push('*');
                        out.push_str(&rendered);
                        out.push('*');
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// Mermaid Diagram Parser & SVG Generator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MermaidNode {
    pub id: String,
    pub label: String,
    pub is_decision: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MermaidEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub dashed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MermaidDiagram {
    Flowchart {
        horizontal: bool,
        nodes: Vec<MermaidNode>,
        edges: Vec<MermaidEdge>,
    },
    Sequence {
        participants: Vec<String>,
        messages: Vec<MermaidEdge>,
    },
    Generic {
        header: String,
        lines: Vec<String>,
    },
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

fn parse_node_token(raw: &str) -> MermaidNode {
    let t = raw.trim().trim_end_matches(';');
    for (open, close, decision) in [
        ("((", "))", false),
        ("([", "])", false),
        ("[[", "]]", false),
        ("[", "]", false),
        ("(", ")", false),
        ("{", "}", true),
    ] {
        if let Some(o_idx) = t.find(open) {
            if let Some(c_idx) = t.rfind(close) {
                if c_idx > o_idx + open.len() {
                    let id = t[..o_idx].trim();
                    let label = t[o_idx + open.len()..c_idx]
                        .trim()
                        .trim_matches('"')
                        .to_string();
                    if !id.is_empty() {
                        return MermaidNode {
                            id: id.to_string(),
                            label: if label.is_empty() { id.to_string() } else { label },
                            is_decision: decision,
                        };
                    }
                }
            }
        }
    }
    let id = t.split_whitespace().next().unwrap_or(t).to_string();
    MermaidNode {
        label: id.clone(),
        id,
        is_decision: false,
    }
}

fn upsert_node(nodes: &mut Vec<MermaidNode>, candidate: MermaidNode) {
    if candidate.id.is_empty() {
        return;
    }
    if let Some(existing) = nodes.iter_mut().find(|n| n.id == candidate.id) {
        if existing.label == existing.id && candidate.label != candidate.id {
            existing.label = candidate.label;
            existing.is_decision = candidate.is_decision;
        }
    } else {
        nodes.push(candidate);
    }
}

/// Parse a Mermaid diagram source string (`graph`/`flowchart`, `sequenceDiagram`, or generic).
pub fn parse_mermaid_diagram(src: &str) -> MermaidDiagram {
    let lines: Vec<&str> = src
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("%%"))
        .collect();
    let Some(&first) = lines.first() else {
        return MermaidDiagram::Generic {
            header: "mermaid".to_string(),
            lines: Vec::new(),
        };
    };
    let lower = first.to_ascii_lowercase();
    if lower.starts_with("graph ") || lower.starts_with("flowchart ") || lower == "flowchart" {
        let dir = first.split_whitespace().nth(1).unwrap_or("TD").to_ascii_uppercase();
        let horizontal = matches!(dir.as_str(), "LR" | "RL");
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        for &line in &lines[1..] {
            if line.starts_with("subgraph ") || line == "end" || line.starts_with("classDef ") {
                continue;
            }
            let arrow_hit = ["-.->", "==>", "-->", "---"]
                .iter()
                .filter_map(|&tok| line.find(tok).map(|idx| (idx, tok)))
                .min_by_key(|(idx, _)| *idx);
            if let Some((idx, tok)) = arrow_hit {
                let left_raw = &line[..idx];
                let mut right_raw = line[idx + tok.len()..].trim();
                let mut edge_label = None;
                if let Some(after_pipe) = right_raw.strip_prefix('|') {
                    if let Some(end_pipe) = after_pipe.find('|') {
                        edge_label = Some(after_pipe[..end_pipe].trim().to_string());
                        right_raw = after_pipe[end_pipe + 1..].trim();
                    }
                }
                let from_node = parse_node_token(left_raw);
                let to_node = parse_node_token(right_raw);
                let from_id = from_node.id.clone();
                let to_id = to_node.id.clone();
                upsert_node(&mut nodes, from_node);
                upsert_node(&mut nodes, to_node);
                if !from_id.is_empty() && !to_id.is_empty() {
                    edges.push(MermaidEdge {
                        from: from_id,
                        to: to_id,
                        label: edge_label,
                        dashed: tok == "-.->",
                    });
                }
            } else {
                let single = parse_node_token(line);
                upsert_node(&mut nodes, single);
            }
        }
        return MermaidDiagram::Flowchart {
            horizontal,
            nodes,
            edges,
        };
    }

    if lower.starts_with("sequencediagram") {
        let mut participants = Vec::new();
        let mut messages = Vec::new();
        let ensure_p = |list: &mut Vec<String>, name: &str| {
            let n = name.trim();
            if !n.is_empty() && !list.iter().any(|p| p == n) {
                list.push(n.to_string());
            }
        };
        for &line in &lines[1..] {
            if let Some(rest) = line
                .strip_prefix("participant ")
                .or_else(|| line.strip_prefix("actor "))
            {
                let name = rest.split(" as ").next().unwrap_or(rest).trim();
                ensure_p(&mut participants, name);
                continue;
            }
            let arrow_hit = ["-->>", "->>", "-->", "->"]
                .iter()
                .filter_map(|&tok| line.find(tok).map(|idx| (idx, tok)))
                .min_by_key(|(idx, _)| *idx);
            if let Some((idx, tok)) = arrow_hit {
                let from = line[..idx].trim();
                let after = line[idx + tok.len()..].trim();
                let (to, msg) = match after.split_once(':') {
                    Some((t, m)) => (t.trim(), Some(m.trim().to_string())),
                    None => (after, None),
                };
                ensure_p(&mut participants, from);
                ensure_p(&mut participants, to);
                messages.push(MermaidEdge {
                    from: from.to_string(),
                    to: to.to_string(),
                    label: msg,
                    dashed: tok.starts_with("--"),
                });
            }
        }
        return MermaidDiagram::Sequence {
            participants,
            messages,
        };
    }

    MermaidDiagram::Generic {
        header: first.to_string(),
        lines: lines[1..].iter().map(|s| (*s).to_string()).collect(),
    }
}

/// Render a Mermaid diagram into a self-contained SVG string rasterizable by `rasterize_svg`.
pub fn mermaid_to_svg(src: &str, is_dark: bool) -> String {
    let diagram = parse_mermaid_diagram(src);
    let (bg, box_fill, stroke, text_fg, accent) = if is_dark {
        ("#1e1e1e", "#252526", "#4fc1ff", "#d4d4d4", "#569cd6")
    } else {
        ("#ffffff", "#f3f3f3", "#0066b8", "#1e1e1e", "#005fb8")
    };

    match diagram {
        MermaidDiagram::Flowchart {
            horizontal,
            nodes,
            edges,
        } if !nodes.is_empty() => {
            let box_w = 120.0f32;
            let box_h = 38.0f32;
            let gap = 36.0f32;
            let pad = 20.0f32;
            let count = nodes.len().min(16);
            let (svg_w, svg_h) = if horizontal {
                (
                    pad * 2.0 + count as f32 * box_w + (count.saturating_sub(1)) as f32 * gap,
                    pad * 2.0 + box_h + 24.0,
                )
            } else {
                (
                    pad * 2.0 + box_w + 140.0,
                    pad * 2.0 + count as f32 * box_h + (count.saturating_sub(1)) as f32 * gap,
                )
            };
            let mut positions: HashMap<&str, (f32, f32)> = HashMap::new();
            for (idx, n) in nodes.iter().take(count).enumerate() {
                let (x, y) = if horizontal {
                    (pad + idx as f32 * (box_w + gap), pad + 12.0)
                } else {
                    (pad + 70.0, pad + idx as f32 * (box_h + gap))
                };
                positions.insert(n.id.as_str(), (x, y));
            }
            let mut body = format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {svg_w:.0} {svg_h:.0}\" width=\"{svg_w:.0}\" height=\"{svg_h:.0}\">\
                 <rect width=\"100%\" height=\"100%\" rx=\"6\" fill=\"{bg}\" stroke=\"{accent}\" stroke-opacity=\"0.35\"/>"
            );
            for e in &edges {
                if let (Some(&(fx, fy)), Some(&(tx, ty))) =
                    (positions.get(e.from.as_str()), positions.get(e.to.as_str()))
                {
                    let (x1, y1, x2, y2) = if horizontal {
                        (fx + box_w, fy + box_h / 2.0, tx, ty + box_h / 2.0)
                    } else {
                        (fx + box_w / 2.0, fy + box_h, tx + box_w / 2.0, ty)
                    };
                    let dash = if e.dashed {
                        " stroke-dasharray=\"5,4\""
                    } else {
                        ""
                    };
                    body.push_str(&format!(
                        "<line x1=\"{x1:.1}\" y1=\"{y1:.1}\" x2=\"{x2:.1}\" y2=\"{y2:.1}\" stroke=\"{stroke}\" stroke-width=\"1.6\"{dash}/>\
                         <circle cx=\"{x2:.1}\" cy=\"{y2:.1}\" r=\"3\" fill=\"{stroke}\"/>"
                    ));
                }
            }
            for n in nodes.iter().take(count) {
                if let Some(&(x, y)) = positions.get(n.id.as_str()) {
                    let rx = if n.is_decision { 14 } else { 5 };
                    body.push_str(&format!(
                        "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{box_w:.1}\" height=\"{box_h:.1}\" rx=\"{rx}\" fill=\"{box_fill}\" stroke=\"{stroke}\" stroke-width=\"1.4\"/>\
                         <title>{}</title>",
                        xml_escape(&n.label)
                    ));
                }
            }
            body.push_str("</svg>");
            body
        }
        MermaidDiagram::Sequence {
            participants,
            messages,
        } if !participants.is_empty() => {
            let col_w = 130.0f32;
            let row_h = 30.0f32;
            let pad = 20.0f32;
            let pcount = participants.len().min(8);
            let mcount = messages.len().min(16);
            let svg_w = pad * 2.0 + pcount as f32 * col_w;
            let svg_h = pad * 2.0 + 44.0 + mcount as f32 * row_h + 16.0;
            let mut body = format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {svg_w:.0} {svg_h:.0}\" width=\"{svg_w:.0}\" height=\"{svg_h:.0}\">\
                 <rect width=\"100%\" height=\"100%\" rx=\"6\" fill=\"{bg}\" stroke=\"{accent}\" stroke-opacity=\"0.35\"/>"
            );
            let mut col_x: HashMap<&str, f32> = HashMap::new();
            for (idx, p) in participants.iter().take(pcount).enumerate() {
                let cx = pad + idx as f32 * col_w + col_w / 2.0;
                col_x.insert(p.as_str(), cx);
                body.push_str(&format!(
                    "<rect x=\"{:.1}\" y=\"{pad:.1}\" width=\"96\" height=\"26\" rx=\"4\" fill=\"{box_fill}\" stroke=\"{stroke}\" stroke-width=\"1.2\"/>\
                     <line x1=\"{cx:.1}\" y1=\"{:.1}\" x2=\"{cx:.1}\" y2=\"{:.1}\" stroke=\"{text_fg}\" stroke-opacity=\"0.35\" stroke-dasharray=\"4,4\"/>\
                     <title>{}</title>",
                    cx - 48.0,
                    pad + 26.0,
                    svg_h - pad,
                    xml_escape(p)
                ));
            }
            for (midx, m) in messages.iter().take(mcount).enumerate() {
                if let (Some(&x1), Some(&x2)) =
                    (col_x.get(m.from.as_str()), col_x.get(m.to.as_str()))
                {
                    let y = pad + 48.0 + midx as f32 * row_h;
                    let dash = if m.dashed {
                        " stroke-dasharray=\"5,3\""
                    } else {
                        ""
                    };
                    body.push_str(&format!(
                        "<line x1=\"{x1:.1}\" y1=\"{y:.1}\" x2=\"{x2:.1}\" y2=\"{y:.1}\" stroke=\"{stroke}\" stroke-width=\"1.5\"{dash}/>\
                         <circle cx=\"{x2:.1}\" cy=\"{y:.1}\" r=\"3\" fill=\"{stroke}\"/>"
                    ));
                }
            }
            body.push_str("</svg>");
            body
        }
        _ => format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 300 64\" width=\"300\" height=\"64\">\
             <rect width=\"300\" height=\"64\" rx=\"6\" fill=\"{box_fill}\" stroke=\"{accent}\" stroke-width=\"1.2\"/>\
             <rect x=\"12\" y=\"20\" width=\"24\" height=\"24\" rx=\"4\" fill=\"{accent}\" fill-opacity=\"0.25\" stroke=\"{stroke}\"/>\
             <line x1=\"46\" y1=\"32\" x2=\"270\" y2=\"32\" stroke=\"{text_fg}\" stroke-opacity=\"0.25\"/>\
             </svg>"
        ),
    }
}

/// Produce readable summary labels drawn alongside a Mermaid diagram SVG (since `resvg` runs
/// without embedded system fonts in minimal headless environments).
fn mermaid_summary_lines(diagram: &MermaidDiagram) -> Vec<String> {
    match diagram {
        MermaidDiagram::Flowchart { nodes, edges, .. } => {
            if !edges.is_empty() {
                edges
                    .iter()
                    .take(12)
                    .map(|e| {
                        let fl = nodes
                            .iter()
                            .find(|n| n.id == e.from)
                            .map_or(e.from.as_str(), |n| n.label.as_str());
                        let tl = nodes
                            .iter()
                            .find(|n| n.id == e.to)
                            .map_or(e.to.as_str(), |n| n.label.as_str());
                        let arrow = if e.dashed { "⇢" } else { "→" };
                        match &e.label {
                            Some(lbl) if !lbl.is_empty() => format!("{fl} {arrow}[{lbl}] {tl}"),
                            _ => format!("{fl} {arrow} {tl}"),
                        }
                    })
                    .collect()
            } else {
                nodes.iter().take(12).map(|n| n.label.clone()).collect()
            }
        }
        MermaidDiagram::Sequence {
            participants,
            messages,
        } => {
            let mut out = vec![format!("Participants: {}", participants.join(", "))];
            for m in messages.iter().take(12) {
                let arrow = if m.dashed { "⇢" } else { "→" };
                match &m.label {
                    Some(lbl) => out.push(format!("{} {arrow} {}: {lbl}", m.from, m.to)),
                    None => out.push(format!("{} {arrow} {}", m.from, m.to)),
                }
            }
            out
        }
        MermaidDiagram::Generic { header, lines } => {
            let mut out = vec![format!("Mermaid: {header}")];
            out.extend(lines.iter().take(8).cloned());
            out
        }
    }
}

// ---------------------------------------------------------------------------
// Segmented Notebook Markdown Preparation, Measurement & Rendering
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownSegment {
    RichText(String),
    DisplayMath { raw: String, formatted: String },
    Mermaid { raw: String, svg: String, summary: Vec<String> },
}

/// Split a notebook Markdown cell into rich Markdown chunks (with `attachment:` resolved and
/// inline `$...$` LaTeX formatted), display math (`$$...$$`) blocks, and `mermaid` diagrams.
pub fn prepare_notebook_markdown(
    source: &str,
    attachments: &CellAttachments,
    is_dark: bool,
) -> Vec<MarkdownSegment> {
    let resolved = resolve_markdown_attachments(source, attachments);
    let mut segments = Vec::new();
    let mut text_buf = String::new();
    let lines: Vec<&str> = resolved.lines().collect();
    let mut i = 0usize;

    let flush_text = |buf: &mut String, out: &mut Vec<MarkdownSegment>| {
        if !buf.trim().is_empty() {
            let transformed = transform_inline_latex(buf);
            out.push(MarkdownSegment::RichText(transformed));
        }
        buf.clear();
    };

    let mut in_other_fence: Option<char> = None;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if let Some(fence_ch) = in_other_fence {
            text_buf.push_str(line);
            text_buf.push('\n');
            if trimmed.starts_with(fence_ch)
                && trimmed.chars().take_while(|&c| c == fence_ch).count() >= 3
                && trimmed.trim_start_matches(fence_ch).trim().is_empty()
            {
                in_other_fence = None;
            }
            i += 1;
            continue;
        }

        // ```mermaid fenced block
        if let Some(rest) = trimmed.strip_prefix("```") {
            let info = rest.trim().to_ascii_lowercase();
            if info == "mermaid" {
                flush_text(&mut text_buf, &mut segments);
                i += 1;
                let mut m_src = String::new();
                while i < lines.len() && !lines[i].trim().starts_with("```") {
                    m_src.push_str(lines[i]);
                    m_src.push('\n');
                    i += 1;
                }
                if i < lines.len() {
                    i += 1;
                }
                let parsed = parse_mermaid_diagram(&m_src);
                let summary = mermaid_summary_lines(&parsed);
                let svg = mermaid_to_svg(&m_src, is_dark);
                segments.push(MarkdownSegment::Mermaid {
                    raw: m_src,
                    svg,
                    summary,
                });
                continue;
            } else {
                in_other_fence = Some('`');
                text_buf.push_str(line);
                text_buf.push('\n');
                i += 1;
                continue;
            }
        }
        if trimmed.starts_with("~~~") {
            in_other_fence = Some('~');
            text_buf.push_str(line);
            text_buf.push('\n');
            i += 1;
            continue;
        }

        // Single-line display math `$$ ... $$`
        if trimmed.starts_with("$$") && trimmed.ends_with("$$") && trimmed.len() > 4 {
            flush_text(&mut text_buf, &mut segments);
            let raw_tex = trimmed[2..trimmed.len() - 2].trim().to_string();
            let formatted = render_latex_to_unicode(&raw_tex);
            segments.push(MarkdownSegment::DisplayMath {
                raw: raw_tex,
                formatted,
            });
            i += 1;
            continue;
        }

        // Multi-line display math `$$\n...\n$$`
        if trimmed == "$$" {
            flush_text(&mut text_buf, &mut segments);
            i += 1;
            let mut raw_tex = String::new();
            while i < lines.len() && lines[i].trim() != "$$" {
                if !raw_tex.is_empty() {
                    raw_tex.push('\n');
                }
                raw_tex.push_str(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            let formatted = render_latex_to_unicode(&raw_tex);
            segments.push(MarkdownSegment::DisplayMath {
                raw: raw_tex,
                formatted,
            });
            continue;
        }

        text_buf.push_str(line);
        text_buf.push('\n');
        i += 1;
    }

    flush_text(&mut text_buf, &mut segments);
    segments
}

/// Measure rendered pixel height of a notebook Markdown cell (incl. LaTeX & Mermaid segments).
#[allow(clippy::too_many_arguments)]
pub fn measure_notebook_markdown(
    source: &str,
    attachments: &CellAttachments,
    is_dark: bool,
    width: f32,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    opts: &MarkdownRenderOptions<'_>,
    image_cache: &DecodedImageCache,
) -> f32 {
    let line_h = font.line_height.max(16.0);
    if source.trim().is_empty() {
        return line_h + 12.0;
    }
    let segments = prepare_notebook_markdown(source, attachments, is_dark);
    if segments.is_empty() {
        return line_h + 12.0;
    }
    let inner_w = (width - 16.0).max(40.0);
    let mut total = 0.0f32;
    for seg in &segments {
        total += match seg {
            MarkdownSegment::RichText(md) => {
                measure_markdown(md, width, theme, font, opts).max(line_h + 6.0)
            }
            MarkdownSegment::DisplayMath { formatted, .. } => {
                let lns = formatted.lines().count().max(1) as f32;
                lns * (line_h * 1.15) + 18.0
            }
            MarkdownSegment::Mermaid { svg, summary, .. } => {
                let img_h = image_cache
                    .rasterize_svg_output(svg, inner_w, theme.editor_foreground)
                    .map(|img| {
                        fit_image_size(img.width as f32, img.height as f32, inner_w, 220.0).1
                    })
                    .unwrap_or(64.0);
                let text_h = (summary.len().max(1) as f32) * (line_h * 0.9);
                img_h + text_h + 26.0
            }
        };
    }
    total.max(line_h + 12.0)
}

/// Render a notebook Markdown cell (attachments, rich Markdown, LaTeX, Mermaid) into `scene`.
#[allow(clippy::too_many_arguments)]
pub fn render_notebook_markdown(
    source: &str,
    attachments: &CellAttachments,
    is_dark: bool,
    bounds: Rect,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    opts: &MarkdownRenderOptions<'_>,
    image_cache: &DecodedImageCache,
    scene: &mut Scene,
) {
    if !bounds.is_finite_positive() {
        return;
    }
    let line_h = font.line_height.max(16.0);
    let segments = prepare_notebook_markdown(source, attachments, is_dark);
    let inner_w = (bounds.width() - 16.0).max(20.0);
    let mut y = bounds.min_y();

    for seg in &segments {
        match seg {
            MarkdownSegment::RichText(md) => {
                let h = measure_markdown(md, bounds.width(), theme, font, opts).max(line_h + 6.0);
                let seg_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), h);
                let _ = render_markdown(md, seg_rect, theme, font, opts, scene);
                y += h;
            }
            MarkdownSegment::DisplayMath { formatted, .. } => {
                let math_lines: Vec<&str> = formatted.lines().collect();
                let math_lh = line_h * 1.15;
                let box_h = math_lines.len().max(1) as f32 * math_lh + 12.0;
                let box_rect = Rect::from_xywh(bounds.min_x() + 8.0, y + 3.0, inner_w, box_h);
                scene.push_finite_quad(
                    Quad::new(box_rect)
                        .with_background(theme.panel_bg)
                        .with_border_edges(
                            theme.activity_bar_active_border,
                            Edges::new(0.0, 0.0, 0.0, 2.0),
                        )
                        .with_corner_radius(3.0),
                );
                for (lidx, mline) in math_lines.iter().enumerate() {
                    let tw = font.text_width(mline);
                    let tx = box_rect.min_x() + ((box_rect.width() - tw) * 0.5).max(12.0);
                    let ty = box_rect.min_y() + 6.0 + lidx as f32 * math_lh;
                    scene.push_finite_text(
                        GlyphRun::new(
                            (*mline).to_string(),
                            Point::new(tx, ty),
                            Rect::from_xywh(box_rect.min_x() + 8.0, ty, (box_rect.width() - 16.0).max(10.0), math_lh),
                            theme.editor_foreground,
                            font.font_size * 1.08,
                        )
                        .with_style(false, true, false),
                    );
                }
                y += box_h + 6.0;
            }
            MarkdownSegment::Mermaid { svg, summary, .. } => {
                let decoded =
                    image_cache.rasterize_svg_output(svg, inner_w, theme.editor_foreground);
                let (dw, dh) = match &decoded {
                    Ok(img) => fit_image_size(img.width as f32, img.height as f32, inner_w - 16.0, 220.0),
                    Err(_) => (inner_w - 16.0, 48.0),
                };
                let sum_lh = line_h * 0.9;
                let total_h = dh + (summary.len().max(1) as f32 * sum_lh) + 20.0;
                let card_rect = Rect::from_xywh(bounds.min_x() + 8.0, y + 3.0, inner_w, total_h);
                scene.push_finite_quad(
                    Quad::new(card_rect)
                        .with_background(theme.panel_bg)
                        .with_border(theme.panel_border, 1.0)
                        .with_corner_radius(4.0),
                );
                scene.push_finite_text(GlyphRun::new(
                    "Mermaid Diagram".to_string(),
                    Point::new(card_rect.min_x() + 8.0, card_rect.min_y() + 2.0),
                    Rect::from_xywh(card_rect.min_x() + 8.0, card_rect.min_y() + 2.0, inner_w - 16.0, 14.0),
                    theme.editor_line_number,
                    font.font_size * 0.75,
                ));
                if let Ok(img) = decoded {
                    scene.push_finite_image(ImageQuad::new(
                        Rect::from_xywh(card_rect.min_x() + 8.0, card_rect.min_y() + 16.0, dw, dh),
                        img,
                    ));
                }
                for (sidx, sline) in summary.iter().enumerate() {
                    let sy = card_rect.min_y() + 18.0 + dh + sidx as f32 * sum_lh;
                    scene.push_finite_text(GlyphRun::new(
                        sline.clone(),
                        Point::new(card_rect.min_x() + 10.0, sy),
                        Rect::from_xywh(card_rect.min_x() + 10.0, sy, (inner_w - 20.0).max(10.0), sum_lh),
                        theme.editor_foreground,
                        font.font_size * 0.85,
                    ));
                }
                y += total_h + 6.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_resolve_markdown_attachments_replaces_known_and_keeps_unknown() {
        let mut attachments = CellAttachments::new();
        let mut img = HashMap::new();
        img.insert("image/png".to_string(), json!("iVBORw0K\nGgo="));
        attachments.insert("chart.png".to_string(), img);

        let md = "Look: ![Chart](attachment:chart.png) and ![Missing](attachment:other.png)";
        let resolved = resolve_markdown_attachments(md, &attachments);
        assert!(resolved.contains("![Chart](data:image/png;base64,iVBORw0KGgo=)"));
        assert!(resolved.contains("![Missing](attachment:other.png)"));
    }

    #[test]
    fn test_latex_rendering_inline_display_and_code_exclusion() {
        assert_eq!(render_latex_to_unicode(r"\alpha^2 + \beta_i = \infty"), "α² + βᵢ = ∞");
        assert_eq!(render_latex_to_unicode(r"\frac{a+b}{c}"), "(a+b)/c");
        assert_eq!(render_latex_to_unicode(r"\sqrt{x+1} \in \mathbb{R}"), "√(x+1) ∈ ℝ");

        let md = "Energy $E = mc^2$, code `$x^2$`, price \\$50.";
        let out = transform_inline_latex(md);
        assert!(out.contains("*E = mc²*"));
        assert!(out.contains("`$x^2$`"));
        assert!(out.contains("$50"));
    }

    #[test]
    fn test_mermaid_flowchart_and_sequence_svg_rasterizes() {
        let flow = "graph LR\nA[Load Data] -->|clean| B(Train Model)\nB -.-> C{Evaluate}\n";
        let svg = mermaid_to_svg(flow, true);
        assert!(svg.starts_with("<svg"));
        let cache = DecodedImageCache::new();
        let img = cache
            .rasterize_svg_output(&svg, 400.0, rustcode_platform::render::Rgba::new(1.0, 1.0, 1.0, 1.0))
            .unwrap();
        assert!(img.width > 0 && img.height > 0);

        let seq = "sequenceDiagram\nClient->>Server: Execute\nServer-->>Client: Result\n";
        let parsed = parse_mermaid_diagram(seq);
        assert!(matches!(parsed, MermaidDiagram::Sequence { ref participants, ref messages } if participants.len() == 2 && messages.len() == 1 + 1));
    }
}
