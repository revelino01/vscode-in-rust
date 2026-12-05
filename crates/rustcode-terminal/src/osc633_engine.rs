#![forbid(unsafe_code)]
//! Typed adapter over the `/rust-anything`-gated [`crate::osc633_terminal`] pure-logic engine
//! (exact diff 2,388/2,388, 0 dropped, 99% coverage, `#![forbid(unsafe_code)]`).

use crate::osc633_terminal as lifted;
use serde::{Deserialize, Serialize};

/// Parsed VS Code OSC 633 shell integration sequence payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Osc633Sequence {
    PromptStart,
    CommandStart,
    CommandExecuted,
    CommandFinished {
        exit_code: Option<i32>,
    },
    CommandLine {
        command_line: String,
        nonce: Option<String>,
    },
    ContinuationStart,
    ContinuationEnd,
    RightPromptStart,
    RightPromptEnd,
    Property {
        name: String,
        value: String,
    },
}

/// Parsed OSC 8 hyperlink control payload (`ESC ] 8 ; params ; uri ST/BEL`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Osc8HyperlinkEvent {
    Open {
        id: Option<String>,
        params: Vec<(String, String)>,
        uri: String,
        safe: bool,
    },
    Close,
}

/// Target of a detected terminal hyperlink.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TerminalLinkTarget {
    Url {
        url: String,
    },
    File {
        path: String,
        line: Option<usize>,
        column: Option<usize>,
    },
    Osc8 {
        uri: String,
        id: Option<String>,
    },
}

/// A detected clickable hyperlink range on a single terminal line (0-based char columns, end-exclusive).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedTerminalLink {
    pub start_col: usize,
    pub end_col: usize,
    pub text: String,
    pub target: TerminalLinkTarget,
}

/// Logical key identifiers supported by the VT/TUI keyboard encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TerminalKey {
    Char(char),
    Enter,
    Escape,
    Backspace,
    Tab,
    Space,
    Insert,
    Delete,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

/// Modifier flags for terminal keyboard and mouse encoding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalKeyModifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub meta: bool,
}

impl TerminalKeyModifiers {
    pub const fn none() -> Self {
        Self {
            shift: false,
            alt: false,
            ctrl: false,
            meta: false,
        }
    }

    /// Standard xterm CSI modifier parameter (`1 + shift(1) + alt(2) + ctrl(4)`),
    /// returning `None` when no modifiers are pressed.
    pub const fn xterm_param(self) -> Option<u8> {
        let bits = (self.shift as u8) | ((self.alt as u8) << 1) | ((self.ctrl as u8) << 2);
        if bits == 0 {
            None
        } else {
            Some(1 + bits)
        }
    }
}

/// Mouse button for VT X10 / SGR (1006) reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TerminalMouseButton {
    Left,
    Middle,
    Right,
    None,
}

/// Mouse action for VT X10 / SGR (1006) reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TerminalMouseAction {
    Press,
    Release,
    Move,
    WheelUp,
    WheelDown,
}

/// Mouse tracking level negotiated by the terminal application (DECSET 1000/1002/1003).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TerminalMouseProtocol {
    #[default]
    None,
    /// DECSET 1000 — report press, release, and wheel.
    X10Click,
    /// DECSET 1002 — report press, release, wheel, and motion while a button is held.
    ButtonEvent,
    /// DECSET 1003 — report all motion even with no button held.
    AnyEvent,
}

/// Active VT input modes reflected from the emulator grid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalInputModes {
    /// DECCKM (`DECSET 1`) — application cursor keys (`\x1bOA` instead of `\x1b[A`).
    pub app_cursor: bool,
    /// `DECSET 2004` — bracketed paste mode (`\x1b[200~` .. `\x1b[201~`).
    pub bracketed_paste: bool,
    /// Mouse tracking mode (`DECSET 1000` / `1002` / `1003`).
    pub mouse_protocol: TerminalMouseProtocol,
    /// `DECSET 1006` — SGR extended mouse reporting (`\x1b[<btn;col;rowM/m`).
    pub sgr_mouse: bool,
    /// Alternate screen buffer active (`DECSET 1049` / `1047` / `47`).
    pub alt_screen: bool,
    /// `DECSET 1004` — focus in/out events (`\x1b[I` / `\x1b[O`).
    pub focus_in_out: bool,
}

/// Unescape a VS Code OSC 633 field value via the gated `osc633_terminal` engine.
pub fn unescape_osc633(input: &str) -> String {
    lifted::unescape_osc633(input)
}

/// Parse a raw OSC 633 payload (`633;...` or framed) via the gated `osc633_terminal` engine.
pub fn parse_osc633_payload(payload: &str) -> Option<Osc633Sequence> {
    let ev = lifted::parse_osc633_payload(payload)?;
    match ev.kind.as_str() {
        "promptStart" => Some(Osc633Sequence::PromptStart),
        "commandStart" => Some(Osc633Sequence::CommandStart),
        "commandExecuted" => Some(Osc633Sequence::CommandExecuted),
        "commandFinished" => Some(Osc633Sequence::CommandFinished {
            exit_code: ev.exit_code,
        }),
        "commandLine" => Some(Osc633Sequence::CommandLine {
            command_line: ev.command_line.unwrap_or_default(),
            nonce: ev.nonce,
        }),
        "continuationStart" => Some(Osc633Sequence::ContinuationStart),
        "continuationEnd" => Some(Osc633Sequence::ContinuationEnd),
        "rightPromptStart" => Some(Osc633Sequence::RightPromptStart),
        "rightPromptEnd" => Some(Osc633Sequence::RightPromptEnd),
        "property" => Some(Osc633Sequence::Property {
            name: ev.property_name?,
            value: ev.property_value.unwrap_or_default(),
        }),
        _ => None,
    }
}

/// Parse a raw OSC 8 hyperlink payload (`8;params;uri` or framed) via the gated `osc633_terminal` engine.
pub fn parse_osc8_payload(payload: &str) -> Option<Osc8HyperlinkEvent> {
    let ev = lifted::parse_osc8_payload(payload)?;
    if ev.kind == "close" {
        Some(Osc8HyperlinkEvent::Close)
    } else if ev.kind == "open" {
        Some(Osc8HyperlinkEvent::Open {
            id: ev.id,
            params: ev.params.into_iter().map(|p| (p.key, p.value)).collect(),
            uri: ev.uri,
            safe: ev.safe,
        })
    } else {
        None
    }
}

/// Returns `true` when `uri` uses an allowlisted safe terminal hyperlink scheme (`http`, `https`,
/// `file`, `mailto`, `vscode`).
pub fn is_safe_osc8_uri(uri: &str) -> bool {
    let payload = format!("8;;{uri}");
    matches!(
        parse_osc8_payload(&payload),
        Some(Osc8HyperlinkEvent::Open { safe: true, .. })
    )
}

/// Detect `https?://` URLs and `file:line:col` / `path(line,col)` / Windows `C:\path:line:col` links
/// on a single plain-text terminal line via the gated `osc633_terminal` engine.
pub fn detect_terminal_links(line: &str) -> Vec<DetectedTerminalLink> {
    lifted::detect_terminal_links(line)
        .into_iter()
        .filter_map(|lnk| {
            if lnk.byte_start > lnk.byte_end
                || lnk.byte_end > line.len()
                || !line.is_char_boundary(lnk.byte_start)
                || !line.is_char_boundary(lnk.byte_end)
            {
                return None;
            }
            let start_col = line[..lnk.byte_start].chars().count();
            let end_col = start_col + line[lnk.byte_start..lnk.byte_end].chars().count();
            let target = if lnk.kind == "url" {
                TerminalLinkTarget::Url { url: lnk.target }
            } else {
                TerminalLinkTarget::File {
                    path: lnk.target,
                    line: lnk.line.and_then(|v| usize::try_from(v).ok()),
                    column: lnk.col.and_then(|v| usize::try_from(v).ok()),
                }
            };
            Some(DetectedTerminalLink {
                start_col,
                end_col,
                text: lnk.text,
                target,
            })
        })
        .collect()
}

/// Encode a key event into VT100/xterm escape bytes via the gated `osc633_terminal` engine.
pub fn encode_vt_key(
    key: TerminalKey,
    modifiers: TerminalKeyModifiers,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    if modifiers.meta {
        return None;
    }
    let mut char_buf = [0u8; 4];
    let key_str: &str = match key {
        TerminalKey::Enter => "Enter",
        TerminalKey::Escape => "Escape",
        TerminalKey::Backspace => "Backspace",
        TerminalKey::Tab => "Tab",
        TerminalKey::Space => "Space",
        TerminalKey::Insert => "Insert",
        TerminalKey::Delete => "Delete",
        TerminalKey::ArrowUp => "ArrowUp",
        TerminalKey::ArrowDown => "ArrowDown",
        TerminalKey::ArrowLeft => "ArrowLeft",
        TerminalKey::ArrowRight => "ArrowRight",
        TerminalKey::Home => "Home",
        TerminalKey::End => "End",
        TerminalKey::PageUp => "PageUp",
        TerminalKey::PageDown => "PageDown",
        TerminalKey::F1 => "F1",
        TerminalKey::F2 => "F2",
        TerminalKey::F3 => "F3",
        TerminalKey::F4 => "F4",
        TerminalKey::F5 => "F5",
        TerminalKey::F6 => "F6",
        TerminalKey::F7 => "F7",
        TerminalKey::F8 => "F8",
        TerminalKey::F9 => "F9",
        TerminalKey::F10 => "F10",
        TerminalKey::F11 => "F11",
        TerminalKey::F12 => "F12",
        TerminalKey::Char(ch) => {
            let effective = if modifiers.shift && !modifiers.ctrl && ch.is_ascii_alphabetic() {
                ch.to_ascii_uppercase()
            } else {
                ch
            };
            effective.encode_utf8(&mut char_buf)
        }
    };
    let encoded = lifted::encode_vt_key(
        key_str,
        modifiers.ctrl,
        modifiers.alt,
        modifiers.shift,
        app_cursor,
    );
    if encoded.is_empty() {
        None
    } else {
        Some(encoded.into_bytes())
    }
}

/// Encode a mouse event into X10 or SGR (`DECSET 1006`) VT reporting bytes via the gated
/// `osc633_terminal` engine (`col_0` and `row_0` are 0-based cell coordinates).
pub fn encode_vt_mouse(
    protocol: TerminalMouseProtocol,
    sgr: bool,
    button: TerminalMouseButton,
    action: TerminalMouseAction,
    col_0: u16,
    row_0: u16,
    modifiers: TerminalKeyModifiers,
) -> Option<Vec<u8>> {
    match protocol {
        TerminalMouseProtocol::None => return None,
        TerminalMouseProtocol::X10Click => {
            if action == TerminalMouseAction::Move {
                return None;
            }
        }
        TerminalMouseProtocol::ButtonEvent => {
            if action == TerminalMouseAction::Move && button == TerminalMouseButton::None {
                return None;
            }
        }
        TerminalMouseProtocol::AnyEvent => {}
    }

    let (act_str, btn_str) = match action {
        TerminalMouseAction::WheelUp => ("wheel", "wheelUp"),
        TerminalMouseAction::WheelDown => ("wheel", "wheelDown"),
        TerminalMouseAction::Press => ("press", mouse_btn_str(button)),
        TerminalMouseAction::Release => ("release", mouse_btn_str(button)),
        TerminalMouseAction::Move => ("move", mouse_btn_str(button)),
    };

    let col_1 = col_0.saturating_add(1);
    let row_1 = row_0.saturating_add(1);
    let alt = modifiers.alt || modifiers.meta;

    if sgr {
        lifted::encode_mouse_sgr(
            act_str,
            btn_str,
            i32::from(col_1),
            i32::from(row_1),
            modifiers.shift,
            alt,
            modifiers.ctrl,
        )
        .map(String::into_bytes)
    } else {
        // Legacy X10 coordinates clamp at 223 (223 + 32 = 255).
        lifted::encode_mouse_x10(
            act_str,
            btn_str,
            col_1.min(223),
            row_1.min(223),
            modifiers.shift,
            alt,
            modifiers.ctrl,
        )
        .map(|arr| arr.to_vec())
    }
}

fn mouse_btn_str(button: TerminalMouseButton) -> &'static str {
    match button {
        TerminalMouseButton::Left => "left",
        TerminalMouseButton::Middle => "middle",
        TerminalMouseButton::Right => "right",
        TerminalMouseButton::None => "none",
    }
}

/// Wrap clipboard text according to bracketed paste mode (`DECSET 2004`) via the gated
/// `osc633_terminal` engine (normalizing newlines to `\r` when bracketed paste is disabled).
pub fn encode_bracketed_paste(text: &str, bracketed_paste_enabled: bool) -> Vec<u8> {
    if bracketed_paste_enabled {
        lifted::encode_bracketed_paste(text, true).into_bytes()
    } else {
        let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
        lifted::encode_bracketed_paste(&normalized, false).into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_osc633_adapter_delegates_to_gated_engine() {
        assert_eq!(parse_osc633_payload("633;A"), Some(Osc633Sequence::PromptStart));
        assert_eq!(parse_osc633_payload("633;B"), Some(Osc633Sequence::CommandStart));
        assert_eq!(parse_osc633_payload("633;C"), Some(Osc633Sequence::CommandExecuted));
        assert_eq!(
            parse_osc633_payload("633;D;127"),
            Some(Osc633Sequence::CommandFinished {
                exit_code: Some(127)
            })
        );
        assert_eq!(
            parse_osc633_payload("633;E;echo hi\\x3b echo \\\\ok\\x0a;nonce-42"),
            Some(Osc633Sequence::CommandLine {
                command_line: "echo hi; echo \\ok\n".to_string(),
                nonce: Some("nonce-42".to_string()),
            })
        );
        assert_eq!(
            parse_osc633_payload("633;P;Cwd=C:\\\\Users\\\\dev"),
            Some(Osc633Sequence::Property {
                name: "Cwd".to_string(),
                value: "C:\\Users\\dev".to_string(),
            })
        );
        assert_eq!(parse_osc633_payload("633;"), None);
        assert_eq!(parse_osc633_payload("633;Z"), None);
    }

    #[test]
    fn test_osc8_safety_and_utf8_link_detection() {
        assert!(is_safe_osc8_uri("https://example.com"));
        assert!(is_safe_osc8_uri("file:///workspace/main.rs"));
        assert!(!is_safe_osc8_uri("javascript:alert(1)"));
        assert_eq!(
            parse_osc8_payload("8;id=abc;https://example.com/docs"),
            Some(Osc8HyperlinkEvent::Open {
                id: Some("abc".to_string()),
                params: vec![("id".to_string(), "abc".to_string())],
                uri: "https://example.com/docs".to_string(),
                safe: true,
            })
        );
        assert_eq!(parse_osc8_payload("8;;"), Some(Osc8HyperlinkEvent::Close));

        let line = "🦀 (https://en.wikipedia.org/wiki/Rust_(lang)). src/main.rs:42:9 lib.ts(10,3) C:\\work\\app.rs:7:2";
        let links = detect_terminal_links(line);
        assert_eq!(links.len(), 4, "links={links:?}");
        // Emoji '🦀' is 1 char (4 UTF-8 bytes) followed by ' (' -> start_col == 3
        assert_eq!(links[0].start_col, 3);
        assert_eq!(
            links[0].target,
            TerminalLinkTarget::Url {
                url: "https://en.wikipedia.org/wiki/Rust_(lang)".to_string()
            }
        );
        assert_eq!(
            links[1].target,
            TerminalLinkTarget::File {
                path: "src/main.rs".to_string(),
                line: Some(42),
                column: Some(9),
            }
        );
        assert_eq!(
            links[2].target,
            TerminalLinkTarget::File {
                path: "lib.ts".to_string(),
                line: Some(10),
                column: Some(3),
            }
        );
        assert_eq!(
            links[3].target,
            TerminalLinkTarget::File {
                path: "C:\\work\\app.rs".to_string(),
                line: Some(7),
                column: Some(2),
            }
        );
    }

    #[test]
    fn test_vt_key_mouse_and_paste_encoding_via_gated_engine() {
        let none = TerminalKeyModifiers::none();
        let shift = TerminalKeyModifiers { shift: true, ..none };
        let alt = TerminalKeyModifiers { alt: true, ..none };
        let ctrl = TerminalKeyModifiers { ctrl: true, ..none };

        assert_eq!(encode_vt_key(TerminalKey::ArrowUp, none, false).as_deref(), Some(b"\x1b[A".as_slice()));
        assert_eq!(encode_vt_key(TerminalKey::ArrowUp, none, true).as_deref(), Some(b"\x1bOA".as_slice()));
        assert_eq!(encode_vt_key(TerminalKey::ArrowRight, ctrl, true).as_deref(), Some(b"\x1b[1;5C".as_slice()));
        assert_eq!(encode_vt_key(TerminalKey::Tab, shift, false).as_deref(), Some(b"\x1b[Z".as_slice()));
        assert_eq!(encode_vt_key(TerminalKey::Char('b'), alt, false).as_deref(), Some(b"\x1bb".as_slice()));
        assert_eq!(encode_vt_key(TerminalKey::Char('a'), shift, false).as_deref(), Some(b"A".as_slice()));
        assert_eq!(encode_vt_key(TerminalKey::F1, none, false).as_deref(), Some(b"\x1bOP".as_slice()));
        assert_eq!(encode_vt_key(TerminalKey::F12, none, false).as_deref(), Some(b"\x1b[24~".as_slice()));
        assert_eq!(encode_vt_key(TerminalKey::F5, shift, false).as_deref(), Some(b"\x1b[15;2~".as_slice()));
        assert_eq!(encode_vt_key(TerminalKey::Insert, none, false).as_deref(), Some(b"\x1b[2~".as_slice()));
        assert_eq!(encode_vt_key(TerminalKey::Delete, ctrl, false).as_deref(), Some(b"\x1b[3;5~".as_slice()));

        assert_eq!(
            encode_vt_mouse(
                TerminalMouseProtocol::X10Click,
                false,
                TerminalMouseButton::Left,
                TerminalMouseAction::Press,
                4,
                2,
                none,
            ),
            Some(vec![0x1b, b'[', b'M', 32, 37, 35])
        );
        assert_eq!(
            encode_vt_mouse(
                TerminalMouseProtocol::AnyEvent,
                true,
                TerminalMouseButton::Left,
                TerminalMouseAction::Release,
                299,
                49,
                ctrl,
            ),
            Some(b"\x1b[<16;300;50m".to_vec())
        );
        assert_eq!(
            encode_vt_mouse(
                TerminalMouseProtocol::X10Click,
                true,
                TerminalMouseButton::None,
                TerminalMouseAction::WheelUp,
                0,
                0,
                none,
            ),
            Some(b"\x1b[<64;1;1M".to_vec())
        );
        assert_eq!(
            encode_bracketed_paste("hello\x1b[201~world", true),
            b"\x1b[200~helloworld\x1b[201~"
        );
        assert_eq!(encode_bracketed_paste("a\r\nb\nc", false), b"a\rb\rc");
    }
}
