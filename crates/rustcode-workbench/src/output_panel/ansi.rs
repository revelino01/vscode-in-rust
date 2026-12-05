//! ANSI SGR color & text-style parser for Output Panel and Test Results logs.
//!
//! Supports standard 8/16 colors, 256-color xterm palette (`38;5;n` / `48;5;n`),
//! 24-bit truecolor (`38;2;r;g;b` / `48;2;r;g;b` plus colon-delimited forms),
//! bold, dim, italic, underline, inverse, strikethrough, selective resets, and strips
//! non-SGR CSI/OSC/ESC sequences cleanly so no raw escape noise reaches display, search, or copy.

use rustcode_platform::render::Rgba;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AnsiStyle {
    pub fg: Option<Rgba>,
    pub bg: Option<Rgba>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub strikethrough: bool,
}

impl AnsiStyle {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn is_plain(&self) -> bool {
        self.fg.is_none()
            && self.bg.is_none()
            && !self.bold
            && !self.dim
            && !self.italic
            && !self.underline
            && !self.inverse
            && !self.strikethrough
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnsiSpan {
    pub text: String,
    pub style: AnsiStyle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedAnsiLine {
    pub plain: String,
    pub spans: Vec<AnsiSpan>,
}

/// VS Code Dark+ inspired 16-color ANSI palette (0..=7 normal, 8..=15 bright).
pub fn ansi_16_color(index: u8) -> Rgba {
    let (r, g, b) = match index {
        0 => (0x00, 0x00, 0x00),  // black
        1 => (0xcd, 0x31, 0x31),  // red
        2 => (0x0d, 0xbc, 0x79),  // green
        3 => (0xe5, 0xe5, 0x10),  // yellow
        4 => (0x24, 0x72, 0xc8),  // blue
        5 => (0xbc, 0x3f, 0xbc),  // magenta
        6 => (0x11, 0xa8, 0xcd),  // cyan
        7 => (0xe5, 0xe5, 0xe5),  // white
        8 => (0x66, 0x66, 0x66),  // bright black
        9 => (0xf1, 0x4c, 0x4c),  // bright red
        10 => (0x23, 0xd1, 0x8b), // bright green
        11 => (0xf5, 0xf5, 0x43), // bright yellow
        12 => (0x3b, 0x8e, 0xea), // bright blue
        13 => (0xd6, 0x70, 0xd6), // bright magenta
        14 => (0x29, 0xb8, 0xdb), // bright cyan
        _ => (0xff, 0xff, 0xff),  // bright white
    };
    rgb_u8(r, g, b)
}

/// Maps an xterm 256-color index (`0..=255`) into an `Rgba`.
pub fn ansi_256_color(index: u8) -> Rgba {
    match index {
        0..=15 => ansi_16_color(index),
        16..=231 => {
            let idx = index - 16;
            let r = idx / 36;
            let g = (idx % 36) / 6;
            let b = idx % 6;
            let cube = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            rgb_u8(cube(r), cube(g), cube(b))
        }
        232..=255 => {
            let level = 8 + (index - 232) * 10;
            rgb_u8(level, level, level)
        }
    }
}

#[inline]
fn rgb_u8(r: u8, g: u8, b: u8) -> Rgba {
    Rgba::rgb(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
}

/// Strips all ANSI control sequences and returns plain display text.
pub fn strip_ansi(input: &str) -> String {
    rustcode_ext_host::tasks::strip_ansi_sequences(input)
}

/// Parses a single line with fresh initial `AnsiStyle`.
pub fn parse_ansi_line(input: &str) -> ParsedAnsiLine {
    let mut style = AnsiStyle::default();
    parse_ansi_with_state(input, &mut style)
}

/// Parses `input` carrying `style` forward across consecutive lines.
pub fn parse_ansi_with_state(input: &str, style: &mut AnsiStyle) -> ParsedAnsiLine {
    if !input.as_bytes().contains(&0x1b) {
        let spans = if input.is_empty() {
            Vec::new()
        } else {
            vec![AnsiSpan {
                text: input.to_string(),
                style: *style,
            }]
        };
        return ParsedAnsiLine {
            plain: input.to_string(),
            spans,
        };
    }

    let bytes = input.as_bytes();
    let mut plain = String::with_capacity(input.len());
    let mut spans: Vec<AnsiSpan> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    i += 1;
                    let param_start = i;
                    let mut final_byte = 0u8;
                    while i < bytes.len() {
                        let b = bytes[i];
                        i += 1;
                        if (0x40..=0x7e).contains(&b) {
                            final_byte = b;
                            break;
                        }
                    }
                    if final_byte == b'm' {
                        let params = &input[param_start..i.saturating_sub(1)];
                        apply_sgr_params(params, style);
                    }
                }
                b']' => {
                    // OSC sequence terminated by BEL (0x07) or ST (ESC \)
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                b'(' | b')' | b'*' | b'+' => {
                    i += 1;
                    if let Some(ch) = input[i..].chars().next() {
                        i += ch.len_utf8();
                    }
                }
                _ => {
                    if let Some(ch) = input[i..].chars().next() {
                        i += ch.len_utf8();
                    } else {
                        i = bytes.len();
                    }
                }
            }
            continue;
        }

        let start = i;
        while i < bytes.len() && bytes[i] != 0x1b {
            i += 1;
        }
        let chunk = &input[start..i];
        if !chunk.is_empty() {
            plain.push_str(chunk);
            if let Some(last) = spans.last_mut() {
                if last.style == *style {
                    last.text.push_str(chunk);
                    continue;
                }
            }
            spans.push(AnsiSpan {
                text: chunk.to_string(),
                style: *style,
            });
        }
    }

    ParsedAnsiLine { plain, spans }
}

fn apply_sgr_params(raw: &str, style: &mut AnsiStyle) {
    if raw.is_empty() {
        style.reset();
        return;
    }
    let tokens: Vec<&str> = raw.split(';').collect();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = tokens[idx].trim();
        // Support ISO-8613-3 colon sub-parameters (e.g. `38:2:0:255:128:0` or `38:2:255:128:0` or `38:5:208`).
        if tok.contains(':') {
            let sub: Vec<u16> = tok
                .split(':')
                .map(|s| s.parse::<u16>().unwrap_or(0))
                .collect();
            if sub.len() >= 3 && (sub[0] == 38 || sub[0] == 48) {
                let is_fg = sub[0] == 38;
                let color = match sub[1] {
                    5 => Some(ansi_256_color(sub[2].min(255) as u8)),
                    2 if sub.len() >= 6 => Some(rgb_u8(
                        sub[3].min(255) as u8,
                        sub[4].min(255) as u8,
                        sub[5].min(255) as u8,
                    )),
                    2 if sub.len() >= 5 => Some(rgb_u8(
                        sub[2].min(255) as u8,
                        sub[3].min(255) as u8,
                        sub[4].min(255) as u8,
                    )),
                    _ => None,
                };
                if let Some(c) = color {
                    if is_fg {
                        style.fg = Some(c);
                    } else {
                        style.bg = Some(c);
                    }
                }
            }
            idx += 1;
            continue;
        }

        let code = if tok.is_empty() {
            0
        } else if let Ok(n) = tok.parse::<u16>() {
            n
        } else {
            idx += 1;
            continue;
        };

        match code {
            0 => style.reset(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline = true,
            7 => style.inverse = true,
            9 => style.strikethrough = true,
            21 | 22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = false,
            27 => style.inverse = false,
            29 => style.strikethrough = false,
            30..=37 => style.fg = Some(ansi_16_color((code - 30) as u8)),
            39 => style.fg = None,
            40..=47 => style.bg = Some(ansi_16_color((code - 40) as u8)),
            49 => style.bg = None,
            90..=97 => style.fg = Some(ansi_16_color((code - 90 + 8) as u8)),
            100..=107 => style.bg = Some(ansi_16_color((code - 100 + 8) as u8)),
            38 | 48 => {
                let is_fg = code == 38;
                let mode = tokens
                    .get(idx + 1)
                    .and_then(|s| s.parse::<u16>().ok());
                match mode {
                    Some(5) => {
                        if let Some(n) = tokens.get(idx + 2).and_then(|s| s.parse::<u8>().ok()) {
                            let c = ansi_256_color(n);
                            if is_fg {
                                style.fg = Some(c);
                            } else {
                                style.bg = Some(c);
                            }
                            idx += 2;
                        }
                    }
                    Some(2) => {
                        if let (Some(r), Some(g), Some(b)) = (
                            tokens.get(idx + 2).and_then(|s| s.parse::<u8>().ok()),
                            tokens.get(idx + 3).and_then(|s| s.parse::<u8>().ok()),
                            tokens.get(idx + 4).and_then(|s| s.parse::<u8>().ok()),
                        ) {
                            let c = rgb_u8(r, g, b);
                            if is_fg {
                                style.fg = Some(c);
                            } else {
                                style.bg = Some(c);
                            }
                            idx += 4;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        idx += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ansi_16_256_truecolor_styles_and_reset() {
        let line = "\x1b[1;3;4;31merr\x1b[0m \x1b[38;5;208morange\x1b[39m \x1b[38;2;10;20;30;48;2;40;50;60mtc\x1b[0m\x1b]0;title\x07";
        let parsed = parse_ansi_line(line);
        assert_eq!(parsed.plain, "err orange tc");
        assert_eq!(parsed.spans[0].text, "err");
        assert!(parsed.spans[0].style.bold);
        assert!(parsed.spans[0].style.italic);
        assert!(parsed.spans[0].style.underline);
        assert_eq!(parsed.spans[0].style.fg, Some(ansi_16_color(1)));

        let orange = parsed.spans.iter().find(|s| s.text == "orange").unwrap();
        assert_eq!(orange.style.fg, Some(ansi_256_color(208)));

        let tc = parsed.spans.iter().find(|s| s.text == "tc").unwrap();
        assert_eq!(tc.style.fg, Some(rgb_u8(10, 20, 30)));
        assert_eq!(tc.style.bg, Some(rgb_u8(40, 50, 60)));

        // UTF-8 safety on ESC followed by multi-byte chars or trailing lone ESC
        assert_eq!(parse_ansi_line("\x1béok").plain, "ok");
        assert_eq!(parse_ansi_line("\x1b(éok").plain, "ok");
        assert_eq!(parse_ansi_line("\x1b[32mcafé\x1b[0m\x1b").plain, "café");
    }
}
