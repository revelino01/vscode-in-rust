//! TextMate / VS Code Snippets parser, expansion engine, session state, and JSON registry.
//!
//! Backed by the `/rust-anything` gated snippet parser & transform engine in [`engine`]
//! (`snippet-engine-rs`: `684/684` exact diff, 0 dropped, gate passed with zero loosened flags).

#![forbid(unsafe_code)]

pub mod engine;

use crate::completion::{CompletionItem, CompletionItemKind};
pub use engine::{
    apply_case_transform, apply_snippet_transform, format_replacement, parse_snippet, SnippetNode,
    SnippetTransform,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const MONTH_NAMES_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const DAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const DAY_NAMES_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

#[derive(Debug, Clone)]
struct LocalDateTime {
    year: i64,
    month: u32,
    day: u32,
    weekday: usize,
    hour: i64,
    minute: i64,
    second: i64,
    unix_secs: i64,
    offset_minutes: i32,
}

impl LocalDateTime {
    fn format_offset(&self) -> String {
        let sign = if self.offset_minutes >= 0 { '+' } else { '-' };
        let abs = self.offset_minutes.unsigned_abs();
        let h = abs / 60;
        let m = abs % 60;
        format!("{sign}{h:02}:{m:02}")
    }
}

fn parse_tz_env_offset(tz: &str) -> Option<i32> {
    let s = tz.trim();
    if s.is_empty() {
        return None;
    }
    if s.eq_ignore_ascii_case("UTC") || s.eq_ignore_ascii_case("GMT") || s == "Z" {
        return Some(0);
    }
    // ISO style "+05:30", "-0800", "+07"
    if s.starts_with('+') || s.starts_with('-') {
        let sign = if s.starts_with('-') { -1 } else { 1 };
        let rest = &s[1..];
        let (h, m) = if let Some((hs, ms)) = rest.split_once(':') {
            (hs.parse::<i32>().ok()?, ms.parse::<i32>().ok()?)
        } else if rest.len() == 4 && rest.bytes().all(|b| b.is_ascii_digit()) {
            (rest[..2].parse::<i32>().ok()?, rest[2..].parse::<i32>().ok()?)
        } else {
            (rest.parse::<i32>().ok()?, 0)
        };
        return Some(sign * (h * 60 + m));
    }
    // POSIX TZ format like "EST5", "UTC-7", "IST-5:30" (note POSIX sign is inverted vs ISO!)
    let alpha_end = s
        .bytes()
        .take_while(|b| b.is_ascii_alphabetic())
        .count();
    if alpha_end >= 3 && alpha_end < s.len() {
        let rest = &s[alpha_end..];
        let (posix_sign, num_part) = if let Some(r) = rest.strip_prefix('-') {
            (-1, r)
        } else if let Some(r) = rest.strip_prefix('+') {
            (1, r)
        } else {
            (1, rest)
        };
        let digits_end = num_part
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b':')
            .count();
        let num_str = &num_part[..digits_end];
        if !num_str.is_empty() {
            let (h, m) = if let Some((hs, ms)) = num_str.split_once(':') {
                (hs.parse::<i32>().ok()?, ms.parse::<i32>().ok()?)
            } else {
                (num_str.parse::<i32>().ok()?, 0)
            };
            // POSIX west-of-UTC is positive, ISO east-of-UTC is positive -> invert sign
            return Some(-posix_sign * (h * 60 + m));
        }
    }
    None
}

#[cfg(unix)]
fn parse_tzif_offset(bytes: &[u8], now_secs: i64) -> Option<i32> {
    if bytes.len() < 44 || &bytes[0..4] != b"TZif" {
        return None;
    }
    let read_u32 = |off: usize| -> Option<usize> {
        let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(slice) as usize)
    };
    let version = bytes[4];
    let (hdr_off, is_64) = if version == b'2' || version == b'3' {
        // Skip v1 payload to reach v2/v3 64-bit header
        let v1_isut = read_u32(20)?;
        let v1_isstd = read_u32(24)?;
        let v1_leap = read_u32(28)?;
        let v1_time = read_u32(32)?;
        let v1_type = read_u32(36)?;
        let v1_char = read_u32(40)?;
        let v2_off = 44 + v1_time * 5 + v1_type * 6 + v1_char + v1_leap * 8 + v1_isstd + v1_isut;
        if bytes.get(v2_off..v2_off + 4) == Some(b"TZif") {
            (v2_off, true)
        } else {
            (0, false)
        }
    } else {
        (0, false)
    };
    let timecnt = read_u32(hdr_off + 32)?;
    let typecnt = read_u32(hdr_off + 36)?;
    if typecnt == 0 {
        return None;
    }
    let data_off = hdr_off + 44;
    let time_size = if is_64 { 8 } else { 4 };
    let times_end = data_off + timecnt * time_size;
    let indices_end = times_end + timecnt;
    let ttinfo_off = indices_end;

    let mut chosen_type = 0usize;
    for idx in 0..timecnt {
        let t_off = data_off + idx * time_size;
        let ts = if is_64 {
            let b: [u8; 8] = bytes.get(t_off..t_off + 8)?.try_into().ok()?;
            i64::from_be_bytes(b)
        } else {
            let b: [u8; 4] = bytes.get(t_off..t_off + 4)?.try_into().ok()?;
            i64::from(i32::from_be_bytes(b))
        };
        if ts <= now_secs {
            chosen_type = *bytes.get(times_end + idx)? as usize;
        } else {
            break;
        }
    }
    let info_pos = ttinfo_off + chosen_type * 6;
    let utoff_bytes: [u8; 4] = bytes.get(info_pos..info_pos + 4)?.try_into().ok()?;
    let utoff_secs = i32::from_be_bytes(utoff_bytes);
    Some(utoff_secs / 60)
}

#[cfg(windows)]
fn detect_windows_local_offset_minutes() -> Option<i32> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "query",
            r"HKLM\SYSTEM\CurrentControlSet\Control\TimeZoneInformation",
            "/v",
            "ActiveTimeBias",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    for line in stdout.lines() {
        if line.contains("ActiveTimeBias") {
            let token = line.split_whitespace().last()?;
            let raw = if let Some(hex) = token.strip_prefix("0x").or_else(|| token.strip_prefix("0X"))
            {
                u32::from_str_radix(hex, 16).ok()? as i32
            } else {
                token.parse::<i32>().ok()?
            };
            // Windows ActiveTimeBias satisfies UTC = Local + Bias => ISO offset = -Bias
            return Some(-raw);
        }
    }
    None
}

/// Detect the system's local timezone offset in minutes east of UTC (e.g. `+420` for `+07:00`,
/// `-300` for `-05:00`), cached once per process without `unsafe` code.
pub fn system_local_timezone_offset_minutes() -> i32 {
    if let Ok(tz) = std::env::var("TZ") {
        if let Some(off) = parse_tz_env_offset(&tz) {
            return off;
        }
    }
    static CACHED_OFFSET: OnceLock<i32> = OnceLock::new();
    *CACHED_OFFSET.get_or_init(|| {
        #[cfg(unix)]
        {
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()) as i64;
            if let Ok(bytes) = std::fs::read("/etc/localtime") {
                if let Some(off) = parse_tzif_offset(&bytes, now_secs) {
                    return off;
                }
            }
        }
        #[cfg(windows)]
        {
            if let Some(off) = detect_windows_local_offset_minutes() {
                return off;
            }
        }
        0
    })
}

fn civil_from_unix_with_offset(unix_secs: i64, offset_minutes: i32) -> LocalDateTime {
    let local_secs = unix_secs + i64::from(offset_minutes) * 60;
    let days = local_secs.div_euclid(86_400);
    let rem = local_secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    // 1970-01-01 was Thursday (index 4 where 0 = Sunday)
    let weekday = (days + 4).rem_euclid(7) as usize;

    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (mp + if mp < 10 { 3 } else { -9 }) as u32;
    let year = y + if month <= 2 { 1 } else { 0 };

    LocalDateTime {
        year,
        month,
        day,
        weekday,
        hour,
        minute,
        second,
        unix_secs,
        offset_minutes,
    }
}

fn local_calendar_now(override_offset: Option<i32>) -> LocalDateTime {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let offset = override_offset.unwrap_or_else(system_local_timezone_offset_minutes);
    civil_from_unix_with_offset(secs, offset)
}

/// Context supplying all VS Code built-in snippet variables (`$TM_*`, `$WORKSPACE_*`,
/// `$CURSOR_*`, `$CURRENT_*` in local timezone, `$CLIPBOARD`, `$RANDOM*`, `$UUID`,
/// `$LINE_COMMENT`, `$BLOCK_COMMENT_*`) and insertion-line indentation.
#[derive(Debug, Clone, Default)]
pub struct SnippetContext {
    pub tm_filename: String,
    pub tm_filename_base: String,
    pub tm_directory: String,
    pub tm_filepath: String,
    pub relative_filepath: String,
    pub tm_line_index: usize,
    pub tm_line_number: usize,
    pub tm_selected_text: String,
    pub tm_current_line: String,
    pub tm_current_word: String,
    pub clipboard: String,
    pub workspace_name: String,
    pub workspace_folder: String,
    pub cursor_index: usize,
    pub line_comment: String,
    pub block_comment_start: String,
    pub block_comment_end: String,
    pub year: String,
    pub month: String,
    pub day: String,
    pub hour: String,
    pub minute: String,
    pub second: String,
    /// Optional explicit timezone offset in minutes east of UTC (e.g. `+420`, `-300`);
    /// defaults to system local timezone when `None`.
    pub timezone_offset_minutes: Option<i32>,
    /// Leading whitespace of the insertion line used for multiline snippet indentation adjustment.
    pub line_indent: String,
}

impl SnippetContext {
    pub fn from_editor(
        filepath: Option<&Path>,
        line_idx: usize,
        line_text: &str,
        selected_text: &str,
        current_word: &str,
        clipboard: &str,
    ) -> Self {
        let dt = local_calendar_now(None);
        let tm_filepath = filepath
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tm_filename = filepath
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let tm_filename_base = filepath
            .and_then(|p| p.file_stem())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let tm_directory = filepath
            .and_then(|p| p.parent())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let line_indent: String = line_text
            .chars()
            .take_while(|&c| c == ' ' || c == '\t')
            .collect();

        Self {
            tm_filename,
            tm_filename_base,
            tm_directory,
            tm_filepath,
            relative_filepath: String::new(),
            tm_line_index: line_idx,
            tm_line_number: line_idx + 1,
            tm_selected_text: selected_text.to_string(),
            tm_current_line: line_text.to_string(),
            tm_current_word: current_word.to_string(),
            clipboard: clipboard.to_string(),
            workspace_name: String::new(),
            workspace_folder: String::new(),
            cursor_index: 0,
            line_comment: "//".to_string(),
            block_comment_start: "/*".to_string(),
            block_comment_end: "*/".to_string(),
            year: format!("{:04}", dt.year),
            month: format!("{:02}", dt.month),
            day: format!("{:02}", dt.day),
            hour: format!("{:02}", dt.hour),
            minute: format!("{:02}", dt.minute),
            second: format!("{:02}", dt.second),
            timezone_offset_minutes: Some(dt.offset_minutes),
            line_indent,
        }
    }

    pub fn with_workspace(mut self, folder: Option<&Path>, name: Option<&str>) -> Self {
        if let Some(f) = folder {
            self.workspace_folder = f.to_string_lossy().into_owned();
            if let Some(n) = name {
                self.workspace_name = n.to_string();
            } else if let Some(base) = f.file_name().and_then(|s| s.to_str()) {
                self.workspace_name = base.to_string();
            }
            if !self.tm_filepath.is_empty() {
                if let Ok(rel) = Path::new(&self.tm_filepath).strip_prefix(f) {
                    self.relative_filepath = rel.to_string_lossy().into_owned();
                }
            }
        } else if let Some(n) = name {
            self.workspace_name = n.to_string();
        }
        self
    }

    pub fn with_cursor_index(mut self, cursor_index: usize) -> Self {
        self.cursor_index = cursor_index;
        self
    }

    pub fn with_timezone_offset(mut self, offset_minutes: i32) -> Self {
        let dt = local_calendar_now(Some(offset_minutes));
        self.timezone_offset_minutes = Some(offset_minutes);
        self.year = format!("{:04}", dt.year);
        self.month = format!("{:02}", dt.month);
        self.day = format!("{:02}", dt.day);
        self.hour = format!("{:02}", dt.hour);
        self.minute = format!("{:02}", dt.minute);
        self.second = format!("{:02}", dt.second);
        self
    }

    pub fn with_line_indent(mut self, indent: impl Into<String>) -> Self {
        self.line_indent = indent.into();
        self
    }

    /// Resolve a VS Code built-in snippet variable by name.
    /// Returns `Some(val)` for known built-in variables (which may be `""`), or `None` if unknown.
    pub fn resolve_variable(&self, name: &str) -> Option<String> {
        let dt = local_calendar_now(self.timezone_offset_minutes);
        let year = if self.year.is_empty() {
            format!("{:04}", dt.year)
        } else {
            self.year.clone()
        };
        let month = if self.month.is_empty() {
            format!("{:02}", dt.month)
        } else {
            self.month.clone()
        };
        let day = if self.day.is_empty() {
            format!("{:02}", dt.day)
        } else {
            self.day.clone()
        };
        let hour = if self.hour.is_empty() {
            format!("{:02}", dt.hour)
        } else {
            self.hour.clone()
        };
        let minute = if self.minute.is_empty() {
            format!("{:02}", dt.minute)
        } else {
            self.minute.clone()
        };
        let second = if self.second.is_empty() {
            format!("{:02}", dt.second)
        } else {
            self.second.clone()
        };
        let month_idx = month
            .parse::<usize>()
            .ok()
            .and_then(|m| m.checked_sub(1))
            .filter(|&m| m < 12)
            .unwrap_or((dt.month as usize).saturating_sub(1).min(11));

        match name {
            "TM_FILENAME" => Some(self.tm_filename.clone()),
            "TM_FILENAME_BASE" => Some(self.tm_filename_base.clone()),
            "TM_DIRECTORY" => Some(self.tm_directory.clone()),
            "TM_FILEPATH" => Some(self.tm_filepath.clone()),
            "RELATIVE_FILEPATH" => Some(if !self.relative_filepath.is_empty() {
                self.relative_filepath.clone()
            } else {
                self.tm_filepath.clone()
            }),
            "TM_LINE_INDEX" => Some(self.tm_line_index.to_string()),
            "TM_LINE_NUMBER" => Some(self.tm_line_number.to_string()),
            "TM_SELECTED_TEXT" | "SELECTION" => Some(self.tm_selected_text.clone()),
            "TM_CURRENT_LINE" => Some(self.tm_current_line.clone()),
            "TM_CURRENT_WORD" => Some(self.tm_current_word.clone()),
            "CLIPBOARD" => Some(self.clipboard.clone()),
            "WORKSPACE_NAME" => Some(self.workspace_name.clone()),
            "WORKSPACE_FOLDER" => Some(self.workspace_folder.clone()),
            "CURSOR_INDEX" => Some(self.cursor_index.to_string()),
            "CURSOR_NUMBER" => Some((self.cursor_index + 1).to_string()),
            "LINE_COMMENT" => Some(self.line_comment.clone()),
            "BLOCK_COMMENT_START" => Some(self.block_comment_start.clone()),
            "BLOCK_COMMENT_END" => Some(self.block_comment_end.clone()),
            "CURRENT_YEAR" => Some(year),
            "CURRENT_YEAR_SHORT" => Some(
                year.chars()
                    .rev()
                    .take(2)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect(),
            ),
            "CURRENT_MONTH" => Some(month),
            "CURRENT_MONTH_NAME" => Some(MONTH_NAMES[month_idx].to_string()),
            "CURRENT_MONTH_NAME_SHORT" => Some(MONTH_NAMES_SHORT[month_idx].to_string()),
            "CURRENT_DATE" => Some(day),
            "CURRENT_DAY_NAME" => Some(DAY_NAMES[dt.weekday].to_string()),
            "CURRENT_DAY_NAME_SHORT" => Some(DAY_NAMES_SHORT[dt.weekday].to_string()),
            "CURRENT_HOUR" => Some(hour),
            "CURRENT_MINUTE" => Some(minute),
            "CURRENT_SECOND" => Some(second),
            "CURRENT_SECONDS_UNIX" => Some(dt.unix_secs.to_string()),
            "CURRENT_TIMEZONE_OFFSET" => Some(dt.format_offset()),
            "UUID" => Some(Uuid::new_v4().to_string()),
            "RANDOM" => {
                let b = *Uuid::new_v4().as_bytes();
                let n = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) % 1_000_000;
                Some(format!("{n:06}"))
            }
            "RANDOM_HEX" => {
                let b = *Uuid::new_v4().as_bytes();
                let n = u32::from_le_bytes([b[0], b[1], b[2], 0]) & 0x00FF_FFFF;
                Some(format!("{n:06x}"))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabstopSite {
    pub start: usize,
    pub end: usize,
    pub is_mirror: bool,
    pub transform: Option<SnippetTransform>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabstopGroup {
    pub index: u32,
    pub sites: Vec<TabstopSite>,
    pub choices: Vec<String>,
    pub current_choice: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedSnippet {
    pub text: String,
    pub tabstops: Vec<TabstopGroup>,
}

/// Normalize bare `\n` newlines inside an [`ExpandedSnippet`] to `\r\n` while keeping
/// every tabstop byte offset strictly synchronized.
pub fn convert_expanded_snippet_to_crlf(expanded: &mut ExpandedSnippet) {
    if !expanded.text.contains('\n') {
        return;
    }
    let src = expanded.text.as_str();
    let mut map = vec![0usize; src.len() + 1];
    let mut out = String::with_capacity(src.len() + 16);
    let mut prev_cr = false;
    for (idx, ch) in src.char_indices() {
        map[idx] = out.len();
        if ch == '\n' && !prev_cr {
            out.push('\r');
        }
        out.push(ch);
        prev_cr = ch == '\r';
    }
    map[src.len()] = out.len();
    for group in &mut expanded.tabstops {
        for site in &mut group.sites {
            site.start = map[site.start.min(src.len())];
            site.end = map[site.end.min(src.len())];
        }
    }
    expanded.text = out;
}

/// Interactive session managing tabstops, linked mirrors, transforms, and choice dropdown UI state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetSession {
    pub tabstops: Vec<TabstopGroup>,
    pub active_group: usize,
    pub finished: bool,
    /// Whether the choice dropdown popup should be presented for the active tabstop.
    pub choice_dropdown_open: bool,
}

impl SnippetSession {
    pub fn from_expanded(origin_byte_offset: usize, mut expanded: ExpandedSnippet) -> Option<Self> {
        if expanded.tabstops.is_empty() {
            return None;
        }
        for grp in &mut expanded.tabstops {
            for site in &mut grp.sites {
                site.start += origin_byte_offset;
                site.end += origin_byte_offset;
            }
        }
        let choice_dropdown_open = expanded
            .tabstops
            .first()
            .is_some_and(|g| !g.choices.is_empty());
        Some(Self {
            tabstops: expanded.tabstops,
            active_group: 0,
            finished: false,
            choice_dropdown_open,
        })
    }

    pub fn active_group_ref(&self) -> Option<&TabstopGroup> {
        (!self.finished)
            .then(|| self.tabstops.get(self.active_group))
            .flatten()
    }

    pub fn active_primary_span(&self) -> Option<(usize, usize)> {
        self.active_group_ref()?
            .sites
            .first()
            .map(|s| (s.start, s.end))
    }

    pub fn active_mirror_spans(&self) -> Vec<(usize, usize)> {
        let Some(grp) = self.active_group_ref() else {
            return Vec::new();
        };
        grp.sites.iter().skip(1).map(|s| (s.start, s.end)).collect()
    }

    /// Active choice list for the current tabstop (`${1|a,b,c|}`), empty if not a choice tabstop.
    pub fn active_choices(&self) -> &[String] {
        self.active_group_ref()
            .map_or(&[], |g| g.choices.as_slice())
    }

    pub fn has_active_choices(&self) -> bool {
        !self.active_choices().is_empty()
    }

    pub fn is_choice_dropdown_open(&self) -> bool {
        !self.finished && self.choice_dropdown_open && self.has_active_choices()
    }

    pub fn open_choice_dropdown(&mut self) -> bool {
        if !self.finished && self.has_active_choices() {
            self.choice_dropdown_open = true;
            true
        } else {
            false
        }
    }

    pub fn close_choice_dropdown(&mut self) {
        self.choice_dropdown_open = false;
    }

    pub fn active_choice_index(&self) -> usize {
        self.active_group_ref().map_or(0, |g| g.current_choice)
    }

    pub fn select_next_choice(&mut self) -> Option<usize> {
        if self.finished {
            return None;
        }
        let grp = self.tabstops.get_mut(self.active_group)?;
        if grp.choices.is_empty() {
            return None;
        }
        grp.current_choice = (grp.current_choice + 1) % grp.choices.len();
        self.choice_dropdown_open = true;
        Some(grp.current_choice)
    }

    pub fn select_prev_choice(&mut self) -> Option<usize> {
        if self.finished {
            return None;
        }
        let grp = self.tabstops.get_mut(self.active_group)?;
        if grp.choices.is_empty() {
            return None;
        }
        grp.current_choice = if grp.current_choice == 0 {
            grp.choices.len() - 1
        } else {
            grp.current_choice - 1
        };
        self.choice_dropdown_open = true;
        Some(grp.current_choice)
    }

    /// Apply the chosen item `choice_idx` to the active choice tabstop and synchronize all mirrors.
    /// Returns buffer edits `(start, end, replacement)` sorted in descending offset order.
    pub fn apply_choice(&mut self, choice_idx: usize) -> Option<Vec<(usize, usize, String)>> {
        if self.finished {
            return None;
        }
        let (p_start, p_end, chosen) = {
            let grp = self.tabstops.get_mut(self.active_group)?;
            let chosen = grp.choices.get(choice_idx)?.clone();
            grp.current_choice = choice_idx;
            let primary = grp.sites.first()?;
            (primary.start, primary.end, chosen)
        };
        let delta = chosen.len() as isize - (p_end.saturating_sub(p_start)) as isize;
        let mut edits = self.update_active_text(&chosen, delta);
        // Include primary site replacement itself, sorted in descending offset order.
        // Note: `update_active_text` returns mirror edits using post-primary coordinates;
        // adjust offsets so all returned edits can be applied cleanly against pre-choice buffer!
        let mut pre_buffer_edits: Vec<(usize, usize, String)> = Vec::with_capacity(edits.len() + 1);
        for (ms, me, rep) in edits.drain(..) {
            if ms >= p_start {
                let adj_s = (ms as isize - delta).max(0) as usize;
                let adj_e = (me as isize - delta).max(adj_s as isize) as usize;
                pre_buffer_edits.push((adj_s, adj_e, rep));
            } else {
                pre_buffer_edits.push((ms, me, rep));
            }
        }
        pre_buffer_edits.push((p_start, p_end, chosen));
        pre_buffer_edits.sort_by_key(|e| std::cmp::Reverse(e.0));
        self.choice_dropdown_open = false;
        Some(pre_buffer_edits)
    }

    /// Move to next tabstop (`Tab`). Returns `true` if another tabstop became active,
    /// or `false` once `$0` / end of snippet is reached (marking the session finished).
    pub fn advance_tabstop(&mut self) -> bool {
        if self.finished {
            return false;
        }
        if let Some(cur) = self.tabstops.get(self.active_group) {
            if cur.index == 0 {
                self.finished = true;
                self.choice_dropdown_open = false;
                return false;
            }
        }
        if self.active_group + 1 < self.tabstops.len() {
            self.active_group += 1;
            self.choice_dropdown_open = self.has_active_choices();
            true
        } else {
            self.finished = true;
            self.choice_dropdown_open = false;
            false
        }
    }

    /// Move to previous tabstop (`Shift+Tab`).
    pub fn prev_tabstop(&mut self) -> bool {
        if self.finished || self.active_group == 0 {
            return false;
        }
        self.active_group -= 1;
        self.choice_dropdown_open = self.has_active_choices();
        true
    }

    pub fn finish(&mut self) {
        self.finished = true;
        self.choice_dropdown_open = false;
    }

    /// Synchronize an arbitrary buffer edit operation `(edit_start, edit_end, inserted_text)`
    /// against the active primary tabstop, shifting all sites and returning descending-ordered
    /// mirror/transform edits (`None` if the edit fell outside the active tabstop, finishing the session).
    pub fn apply_edit_op(
        &mut self,
        edit_start: usize,
        edit_end: usize,
        inserted_text: &str,
        read_updated_primary: impl FnOnce(usize, usize) -> String,
    ) -> Option<Vec<(usize, usize, String)>> {
        if self.finished {
            return None;
        }
        let (p_start, p_end) = self.active_primary_span()?;
        if edit_start > edit_end || edit_start < p_start || edit_end > p_end {
            self.finish();
            return None;
        }
        let deleted_len = edit_end.saturating_sub(edit_start);
        let delta = inserted_text.len() as isize - deleted_len as isize;
        let new_p_end = (p_end as isize + delta).max(p_start as isize) as usize;
        let new_primary_value = read_updated_primary(p_start, new_p_end);
        self.choice_dropdown_open = false;
        Some(self.update_active_text_internal(
            &new_primary_value,
            delta,
            Some((edit_start, edit_end, edit_start + inserted_text.len())),
        ))
    }

    /// Update the active tabstop primary site and synchronize all linked mirrors/transforms.
    /// Returns mirror/transform edits sorted in descending `(start, end, replacement)` order
    /// so applying them sequentially preserves earlier offsets.
    pub fn update_active_text(
        &mut self,
        new_primary_value: &str,
        primary_delta: isize,
    ) -> Vec<(usize, usize, String)> {
        self.update_active_text_internal(new_primary_value, primary_delta, None)
    }

    fn update_active_text_internal(
        &mut self,
        new_primary_value: &str,
        primary_delta: isize,
        edit_range: Option<(usize, usize, usize)>,
    ) -> Vec<(usize, usize, String)> {
        if self.finished || self.active_group >= self.tabstops.len() {
            return Vec::new();
        }
        let (primary_old_start, primary_old_end) = match self.tabstops[self.active_group].sites.first()
        {
            Some(s) => (s.start, s.end),
            None => return Vec::new(),
        };
        let primary_new_end = (primary_old_start as isize
            + (primary_old_end.saturating_sub(primary_old_start)) as isize
            + primary_delta)
            .max(primary_old_start as isize) as usize;

        // First collect mirror sites (referencing post-primary offsets before mirror edits)
        let mut pending_mirror_edits: Vec<(usize, isize, usize, usize, String)> = Vec::new();
        for (site_idx, site) in self.tabstops[self.active_group]
            .sites
            .iter()
            .enumerate()
            .skip(1)
        {
            let shift_from_primary = if site.start >= primary_old_end {
                primary_delta
            } else {
                0
            };
            let s_start = (site.start as isize + shift_from_primary).max(0) as usize;
            let s_end = (site.end as isize + shift_from_primary).max(s_start as isize) as usize;
            let replacement = if let Some(tr) = &site.transform {
                apply_snippet_transform(new_primary_value, tr)
            } else {
                new_primary_value.to_string()
            };
            let old_len = s_end.saturating_sub(s_start);
            let m_delta = replacement.len() as isize - old_len as isize;
            pending_mirror_edits.push((site_idx, m_delta, s_start, s_end, replacement));
        }

        // Update primary site's own end & shift/clamp all other sites (including nested tabstops)
        if let Some((edit_start, edit_end, edit_new_end)) = edit_range {
            self.shift_sites_for_primary_edit(primary_old_end, edit_start, edit_end, edit_new_end);
        } else {
            self.shift_sites_for_primary(
                primary_old_start,
                primary_old_end,
                primary_delta,
                primary_new_end,
            );
        }
        self.tabstops[self.active_group].sites[0].end = primary_new_end;

        // Apply mirror edits in descending offset order so returned edits never invalidate each other
        let mut out = Vec::with_capacity(pending_mirror_edits.len());
        pending_mirror_edits.sort_by_key(|a| std::cmp::Reverse(a.2));
        for (site_idx, m_delta, s_start, s_end, replacement) in pending_mirror_edits {
            self.shift_sites_after_mirror(self.active_group, site_idx, s_start, s_end, m_delta);
            self.tabstops[self.active_group].sites[site_idx].start = s_start;
            self.tabstops[self.active_group].sites[site_idx].end = s_start + replacement.len();
            out.push((s_start, s_end, replacement));
        }
        out
    }

    fn shift_sites_for_primary_edit(
        &mut self,
        primary_old_end: usize,
        edit_start: usize,
        edit_end: usize,
        edit_new_end: usize,
    ) {
        if edit_start == edit_end && edit_new_end == edit_end {
            return;
        }
        for (g_idx, grp) in self.tabstops.iter_mut().enumerate() {
            for (s_idx, site) in grp.sites.iter_mut().enumerate() {
                if g_idx == self.active_group && s_idx == 0 {
                    continue;
                }
                let shift_zero_at_start = site.start >= primary_old_end;
                adjust_span_for_edit(site, edit_start, edit_end, edit_new_end, shift_zero_at_start);
            }
        }
    }

    fn shift_sites_for_primary(
        &mut self,
        primary_start: usize,
        primary_end: usize,
        delta: isize,
        primary_new_end: usize,
    ) {
        if delta == 0 {
            return;
        }
        for (g_idx, grp) in self.tabstops.iter_mut().enumerate() {
            for (s_idx, site) in grp.sites.iter_mut().enumerate() {
                if g_idx == self.active_group && s_idx == 0 {
                    continue;
                }
                if site.start >= primary_end {
                    site.start = (site.start as isize + delta).max(0) as usize;
                    site.end = (site.end as isize + delta).max(site.start as isize) as usize;
                } else if site.start <= primary_start && site.end >= primary_end {
                    site.end = (site.end as isize + delta).max(site.start as isize) as usize;
                } else if site.end > primary_start {
                    // Nested or partially overlapping site inside the active primary: clamp in-bounds
                    site.start = site.start.min(primary_new_end);
                    site.end = site.end.min(primary_new_end);
                }
            }
        }
    }

    fn shift_sites_after_mirror(
        &mut self,
        mirror_group: usize,
        mirror_site: usize,
        m_start: usize,
        m_end: usize,
        delta: isize,
    ) {
        if delta == 0 {
            return;
        }
        for (g_idx, grp) in self.tabstops.iter_mut().enumerate() {
            for (s_idx, site) in grp.sites.iter_mut().enumerate() {
                if g_idx == mirror_group && s_idx == mirror_site {
                    continue;
                }
                if site.start >= m_end || (site.start > m_start) {
                    site.start = (site.start as isize + delta).max(0) as usize;
                    site.end = (site.end as isize + delta).max(site.start as isize) as usize;
                } else if site.start <= m_start && site.end >= m_end && site.end > m_start {
                    site.end = (site.end as isize + delta).max(site.start as isize) as usize;
                }
            }
        }
    }
}

fn adjust_span_for_edit(
    site: &mut TabstopSite,
    edit_start: usize,
    edit_end: usize,
    edit_new_end: usize,
    shift_zero_width_at_start: bool,
) {
    let delta = edit_new_end as isize - edit_end as isize;
    if site.start >= edit_end
        && (site.start > edit_start || edit_end > edit_start || shift_zero_width_at_start)
    {
        site.start = (site.start as isize + delta).max(0) as usize;
        site.end = (site.end as isize + delta).max(site.start as isize) as usize;
    } else if site.end <= edit_start {
        // Strictly before edit (or zero-width anchored before a pure insertion): unchanged.
    } else if site.start <= edit_start && site.end >= edit_end {
        // Site encloses the edit range: adjust its end by delta.
        site.end = (site.end as isize + delta).max(site.start as isize) as usize;
    } else if site.start >= edit_start && site.end <= edit_end {
        // Site was completely overwritten by the edit: collapse to the end of inserted text.
        site.start = edit_new_end;
        site.end = edit_new_end;
    } else if site.start < edit_start && site.end <= edit_end {
        // Tail of site overlapped the deleted range: clamp end to edit_start.
        site.end = edit_start;
    } else {
        // Head of site overlapped the deleted range (edit_start <= site.start < edit_end < site.end).
        site.start = edit_new_end;
        site.end = (site.end as isize + delta).max(edit_new_end as isize) as usize;
    }
}

fn indent_multiline_value(value: &str, indent: &str) -> String {
    if indent.is_empty() || !value.contains('\n') {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + indent.len() * 4);
    for (idx, part) in value.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
            if !part.is_empty() {
                out.push_str(indent);
            }
        }
        out.push_str(part);
    }
    out
}

fn collect_defaults(
    nodes: &[SnippetNode],
    ctx: &SnippetContext,
    defaults_by_index: &mut HashMap<u32, String>,
) -> String {
    let mut out = String::new();
    for node in nodes {
        match node {
            SnippetNode::Text(s) => out.push_str(s),
            SnippetNode::Variable {
                name,
                fallback,
                transform,
            } => {
                let resolved = ctx.resolve_variable(name);
                let mut base = if let Some(v) = resolved.as_deref().filter(|v| !v.is_empty()) {
                    v.to_string()
                } else if !fallback.is_empty() {
                    collect_defaults(fallback, ctx, defaults_by_index)
                } else if resolved.is_some() {
                    String::new()
                } else {
                    name.clone()
                };
                if let Some(tr) = transform {
                    base = apply_snippet_transform(&base, tr);
                }
                out.push_str(&base);
            }
            SnippetNode::Tabstop {
                index,
                placeholder,
                choices,
                ..
            } => {
                if let Some(first) = choices.first() {
                    defaults_by_index
                        .entry(*index)
                        .or_insert_with(|| first.clone());
                    out.push_str(first);
                } else if !placeholder.is_empty() {
                    let val = collect_defaults(placeholder, ctx, defaults_by_index);
                    defaults_by_index
                        .entry(*index)
                        .or_insert_with(|| val.clone());
                    out.push_str(&val);
                }
            }
        }
    }
    out
}

type RawSnippetSiteEntry = (usize, usize, Option<SnippetTransform>, Vec<String>, bool);
type RawSnippetSiteMap = BTreeMap<u32, Vec<RawSnippetSiteEntry>>;

/// Expand a VS Code snippet template using `ctx` (including variable expansion, conditionals,
/// case transforms, forward/backward mirrors, nested placeholders, and multiline indentation).
pub fn expand_snippet_with_context(template: &str, ctx: &SnippetContext) -> ExpandedSnippet {
    let nodes = parse_snippet(template);
    let mut defaults_by_index: HashMap<u32, String> = HashMap::new();
    let _ = collect_defaults(&nodes, ctx, &mut defaults_by_index);

    let mut text = String::new();
    let mut raw_sites: RawSnippetSiteMap = BTreeMap::new();
    let line_indent = ctx.line_indent.as_str();

    fn render_nodes(
        nodes: &[SnippetNode],
        ctx: &SnippetContext,
        line_indent: &str,
        defaults_by_index: &HashMap<u32, String>,
        text: &mut String,
        raw_sites: &mut RawSnippetSiteMap,
    ) {
        for (idx, node) in nodes.iter().enumerate() {
            match node {
                SnippetNode::Text(val) => {
                    if line_indent.is_empty() || !val.contains('\n') {
                        text.push_str(val);
                    } else {
                        let parts: Vec<&str> = val.split('\n').collect();
                        text.push_str(parts[0]);
                        for (i, part) in parts.iter().enumerate().skip(1) {
                            text.push('\n');
                            let is_last_empty = i == parts.len() - 1 && part.is_empty();
                            let has_more = !is_last_empty
                                || nodes
                                    .get(idx + 1)
                                    .is_some_and(|n| !matches!(n, SnippetNode::Text(_)));
                            if has_more {
                                text.push_str(line_indent);
                            }
                            text.push_str(part);
                        }
                    }
                }
                SnippetNode::Variable {
                    name,
                    fallback,
                    transform,
                } => {
                    let resolved = ctx.resolve_variable(name);
                    if let Some(v) = resolved.as_deref().filter(|v| !v.is_empty()) {
                        let final_val = if let Some(tr) = transform {
                            apply_snippet_transform(v, tr)
                        } else {
                            v.to_string()
                        };
                        text.push_str(&indent_multiline_value(&final_val, line_indent));
                    } else if !fallback.is_empty() {
                        if let Some(tr) = transform {
                            let mut dummy = HashMap::new();
                            let fb = collect_defaults(fallback, ctx, &mut dummy);
                            let transformed = apply_snippet_transform(&fb, tr);
                            text.push_str(&indent_multiline_value(&transformed, line_indent));
                        } else {
                            render_nodes(
                                fallback,
                                ctx,
                                line_indent,
                                defaults_by_index,
                                text,
                                raw_sites,
                            );
                        }
                    } else if resolved.is_some() {
                        // Known variable with empty value and no fallback -> empty string
                    } else {
                        let final_val = if let Some(tr) = transform {
                            apply_snippet_transform(name, tr)
                        } else {
                            name.clone()
                        };
                        text.push_str(&final_val);
                    }
                }
                SnippetNode::Tabstop {
                    index,
                    placeholder,
                    transform,
                    choices,
                } => {
                    let start = text.len();
                    if let Some(first) = choices.first() {
                        text.push_str(&indent_multiline_value(first, line_indent));
                    } else if !placeholder.is_empty() {
                        render_nodes(
                            placeholder,
                            ctx,
                            line_indent,
                            defaults_by_index,
                            text,
                            raw_sites,
                        );
                    } else if let Some(tr) = transform {
                        let src = defaults_by_index.get(index).map_or("", String::as_str);
                        let transformed = apply_snippet_transform(src, tr);
                        text.push_str(&indent_multiline_value(&transformed, line_indent));
                    } else if let Some(prev) = defaults_by_index.get(index) {
                        if !prev.is_empty() {
                            text.push_str(&indent_multiline_value(prev, line_indent));
                        }
                    }
                    let end = text.len();
                    let has_default = !placeholder.is_empty() || !choices.is_empty();
                    raw_sites.entry(*index).or_default().push((
                        start,
                        end,
                        transform.clone(),
                        choices.clone(),
                        has_default,
                    ));
                }
            }
        }
    }

    render_nodes(
        &nodes,
        ctx,
        line_indent,
        &defaults_by_index,
        &mut text,
        &mut raw_sites,
    );

    let mut ordered_indices: Vec<u32> = raw_sites.keys().copied().filter(|&i| i > 0).collect();
    ordered_indices.sort_unstable();
    if raw_sites.contains_key(&0) {
        ordered_indices.push(0);
    }

    let tabstops = ordered_indices
        .into_iter()
        .filter_map(|idx| {
            let mut list = raw_sites.remove(&idx)?;
            if list.is_empty() {
                return None;
            }
            // Choose the primary editable site: first occurrence with placeholder/choices,
            // else first occurrence without a transform, else index 0.
            let primary_pos = list
                .iter()
                .position(|(_, _, tr, _, has_def)| *has_def && tr.is_none())
                .or_else(|| list.iter().position(|(_, _, tr, _, _)| tr.is_none()))
                .unwrap_or(0);
            if primary_pos > 0 {
                let primary = list.remove(primary_pos);
                list.insert(0, primary);
            }
            let mut choices = Vec::new();
            let sites = list
                .into_iter()
                .enumerate()
                .map(|(pos, (start, end, transform, c, _))| {
                    if choices.is_empty() && !c.is_empty() {
                        choices = c;
                    }
                    TabstopSite {
                        start,
                        end,
                        is_mirror: pos > 0,
                        transform,
                    }
                })
                .collect();
            Some(TabstopGroup {
                index: idx,
                sites,
                choices,
                current_choice: 0,
            })
        })
        .collect();

    ExpandedSnippet { text, tabstops }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetDefinition {
    pub name: String,
    pub prefixes: Vec<String>,
    pub body: String,
    pub description: Option<String>,
    pub scope: Option<String>,
}

/// Registry holding user, global (`.code-snippets`), and extension snippets per language ID.
#[derive(Debug, Clone, Default)]
pub struct SnippetRegistry {
    by_language: HashMap<String, Vec<SnippetDefinition>>,
    global_snippets: Vec<SnippetDefinition>,
}

pub fn strip_jsonc_comments_and_trailing_commas(raw: &str) -> String {
    // Pass 1: strip // and /* */ comments outside string literals
    let mut no_comments = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let n = chars.len();
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;
    while i < n {
        let c = chars[i];
        if in_str {
            no_comments.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            no_comments.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < n && chars[i + 1] == '/' {
            i += 2;
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < n && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < n && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        no_comments.push(c);
        i += 1;
    }

    // Pass 2: strip trailing commas before } or ] outside string literals
    let mut out = String::with_capacity(no_comments.len());
    let chars2: Vec<char> = no_comments.chars().collect();
    let m = chars2.len();
    i = 0;
    in_str = false;
    esc = false;
    while i < m {
        let c = chars2[i];
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ',' {
            let mut j = i + 1;
            while j < m && chars2[j].is_whitespace() {
                j += 1;
            }
            if j < m && matches!(chars2[j], '}' | ']') {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

fn parse_snippet_entries(json_str: &str, label: &str) -> Result<Vec<SnippetDefinition>, String> {
    let cleaned = strip_jsonc_comments_and_trailing_commas(json_str);
    let root: Value = serde_json::from_str(&cleaned)
        .map_err(|e| format!("Failed parsing snippets JSON for '{label}': {e}"))?;
    let Some(map) = root.as_object() else {
        return Err("Snippets file root must be a JSON object".to_string());
    };
    let mut defs = Vec::new();
    for (name, val) in map {
        let Some(obj) = val.as_object() else {
            continue;
        };
        let prefixes = match obj.get("prefix") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(arr)) => arr
                .iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect(),
            _ => continue,
        };
        let body = match obj.get("body") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(arr)) => arr
                .iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => continue,
        };
        let description = obj
            .get("description")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let scope = obj
            .get("scope")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        defs.push(SnippetDefinition {
            name: name.clone(),
            prefixes,
            body,
            description,
            scope,
        });
    }
    Ok(defs)
}

impl SnippetRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a [`SnippetRegistry`] pre-populated with built-in language snippets
    /// (Rust, TypeScript/JavaScript/JSX/TSX, Python, Go, HTML, etc.) supporting tabstops,
    /// linked mirrors, choices, multiline indentation, and `$TM_*` variables.
    pub fn with_builtins() -> Self {
        let mut reg = Self::new();
        let add = |reg: &mut Self, lang: &str, name: &str, prefix: &str, body: &str, desc: &str| {
            reg.register_snippet(
                lang,
                SnippetDefinition {
                    name: name.to_string(),
                    prefixes: vec![prefix.to_string()],
                    body: body.to_string(),
                    description: Some(desc.to_string()),
                    scope: Some(lang.to_string()),
                },
            );
        };

        // Rust built-in snippets
        add(
            &mut reg,
            "rust",
            "Function",
            "fn",
            "fn ${1:name}(${2:arg}: ${3:Type}) {\n    $0\n}",
            "Define a Rust function",
        );
        add(
            &mut reg,
            "rust",
            "Public Function",
            "pfn",
            "pub fn ${1:name}(${2:arg}: ${3|i32,u64,usize,String,&str|}) -> ${4:()} {\n    $0\n}",
            "Define a public Rust function with choice return/param types",
        );
        add(
            &mut reg,
            "rust",
            "Test Function",
            "test",
            "#[test]\nfn ${1:test_name}() {\n    $0\n}",
            "Define a Rust unit test",
        );
        add(
            &mut reg,
            "rust",
            "Struct & Impl",
            "struct",
            "#[derive(Debug, Clone)]\npub struct ${1:Name} {\n    pub ${2:field}: ${3:String},\n}\n\nimpl $1 {\n    pub fn new(${2}: ${3}) -> Self {\n        Self { ${2} }\n    }\n    $0\n}",
            "Define a Rust struct with mirrored impl block",
        );
        add(
            &mut reg,
            "rust",
            "Println",
            "pln",
            "println!(\"${1:{:?}}\", ${2:value});$0",
            "Print formatted line to stdout",
        );
        add(
            &mut reg,
            "rust",
            "Match Expression",
            "match",
            "match ${1:expr} {\n    ${2:pattern} => ${3:todo!()},\n    _ => $0,\n}",
            "Match expression",
        );

        // JavaScript / TypeScript / JSX / TSX built-in snippets
        for lang in ["javascript", "typescript", "javascriptreact", "typescriptreact"] {
            add(
                &mut reg,
                lang,
                "Function Declaration",
                "fn",
                "function ${1:name}(${2:params}) {\n  $0\n}",
                "Declare a function",
            );
            add(
                &mut reg,
                lang,
                "Arrow Function",
                "afn",
                "const ${1:name} = (${2:params}) => {\n  $0\n};",
                "Declare an arrow function",
            );
            add(
                &mut reg,
                lang,
                "Console Log",
                "clg",
                "console.${1|log,warn,error,debug|}(${2:value});$0",
                "Log output to console",
            );
            add(
                &mut reg,
                lang,
                "If Else",
                "ife",
                "if (${1:condition}) {\n  ${2}\n} else {\n  $0\n}",
                "If-else block",
            );
        }
        for lang in ["javascriptreact", "typescriptreact"] {
            add(
                &mut reg,
                lang,
                "React Function Component",
                "rfc",
                "export function ${1:${TM_FILENAME_BASE}}() {\n  return (\n    <div>$0</div>\n  );\n}",
                "Create a React function component named after the current file",
            );
        }

        // Python built-in snippets
        add(
            &mut reg,
            "python",
            "Function Definition",
            "def",
            "def ${1:name}(${2:args}):\n    ${3:pass}$0",
            "Define a Python function",
        );
        add(
            &mut reg,
            "python",
            "Class Definition",
            "class",
            "class ${1:ClassName}:\n    def __init__(self${2:, arg}):\n        $0",
            "Define a Python class",
        );
        add(
            &mut reg,
            "python",
            "Main Guard",
            "ifmain",
            "if __name__ == \"__main__\":\n    $0",
            "Python main entry point guard",
        );

        // Go built-in snippets
        add(
            &mut reg,
            "go",
            "Function",
            "func",
            "func ${1:name}(${2:params}) ${3:error} {\n\t$0\n}",
            "Define a Go function",
        );
        add(
            &mut reg,
            "go",
            "If Err != Nil",
            "iferr",
            "if err != nil {\n\treturn ${1:err}\n}$0",
            "Check Go error",
        );

        reg
    }

    /// Merge all user or extension snippets from `other` into this registry.
    pub fn merge_from(&mut self, other: &SnippetRegistry) {
        for (lang, defs) in &other.by_language {
            self.by_language
                .entry(lang.clone())
                .or_default()
                .extend(defs.iter().cloned());
        }
        self.global_snippets
            .extend(other.global_snippets.iter().cloned());
    }

    pub fn register_snippet(&mut self, language_id: &str, def: SnippetDefinition) {
        self.by_language
            .entry(language_id.to_string())
            .or_default()
            .push(def);
    }

    pub fn load_vscode_json(&mut self, language_id: &str, json_str: &str) -> Result<usize, String> {
        let defs = parse_snippet_entries(json_str, language_id)?;
        let mut added = 0;
        for def in defs {
            if let Some(scope_str) = def.scope.as_deref().filter(|s| !s.trim().is_empty()) {
                let mut matched_any = false;
                for lang in scope_str.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    self.by_language
                        .entry(lang.to_string())
                        .or_default()
                        .push(def.clone());
                    matched_any = true;
                }
                if !matched_any {
                    self.by_language
                        .entry(language_id.to_string())
                        .or_default()
                        .push(def);
                }
            } else {
                self.by_language
                    .entry(language_id.to_string())
                    .or_default()
                    .push(def);
            }
            added += 1;
        }
        Ok(added)
    }

    /// Load a VS Code global/project `.code-snippets` file where entries may specify comma-separated
    /// `"scope": "rust,toml"` or omit `"scope"` to apply globally to all languages.
    pub fn load_global_snippets_json(&mut self, json_str: &str) -> Result<usize, String> {
        let defs = parse_snippet_entries(json_str, "global")?;
        let mut added = 0;
        for def in defs {
            if let Some(scope_str) = def.scope.as_deref().filter(|s| !s.trim().is_empty()) {
                for lang in scope_str.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    self.by_language
                        .entry(lang.to_string())
                        .or_default()
                        .push(def.clone());
                }
            } else {
                self.global_snippets.push(def);
            }
            added += 1;
        }
        Ok(added)
    }

    pub fn snippets_for_language(&self, language_id: &str) -> &[SnippetDefinition] {
        self.by_language
            .get(language_id)
            .map_or(&[], Vec::as_slice)
    }

    /// Return all snippets applicable to `language_id`, including global `.code-snippets`.
    pub fn all_snippets_for_language(&self, language_id: &str) -> Vec<&SnippetDefinition> {
        let mut out: Vec<&SnippetDefinition> = self
            .snippets_for_language(language_id)
            .iter()
            .collect();
        out.extend(self.global_snippets.iter());
        out
    }

    pub fn matching_prefix(&self, language_id: &str, prefix: &str) -> Vec<&SnippetDefinition> {
        self.all_snippets_for_language(language_id)
            .into_iter()
            .filter(|s| s.prefixes.iter().any(|p| p.starts_with(prefix)))
            .collect()
    }

    /// Build autocomplete [`CompletionItem`]s for snippets matching `(language_id, prefix)`,
    /// ready to merge into `AutocompleteWidget` / `EditorView`.
    pub fn completion_items_for_language(
        &self,
        language_id: &str,
        prefix: &str,
    ) -> Vec<CompletionItem> {
        let mut items = Vec::new();
        for def in self.matching_prefix(language_id, prefix) {
            for pfx in &def.prefixes {
                if pfx.starts_with(prefix) {
                    let mut item = CompletionItem::new(pfx.clone())
                        .with_kind(CompletionItemKind::Snippet)
                        .with_detail(def.name.clone())
                        .with_insert_text(def.body.clone());
                    if let Some(desc) = &def.description {
                        item = item.with_doc(desc.clone());
                    }
                    items.push(item);
                }
            }
        }
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_snippet_expansion_mirrors_choices_variables_and_transforms() {
        let ctx = SnippetContext::from_editor(
            Some(Path::new("/src/user_service.rs")),
            9,
            "    ",
            "hello",
            "hello",
            "clip",
        );
        let tpl = "pub fn ${1:my_handler}(val: ${2|i32,u64,String|}) {\n    // file: ${TM_FILENAME_BASE/(_)/-/g} mirror: ${1/(.*)/${1:/upcase}/}\n    $0\n}";
        let exp = expand_snippet_with_context(tpl, &ctx);
        assert!(exp.text.contains("pub fn my_handler(val: i32)"));
        assert!(exp.text.contains("// file: user-service mirror: MY_HANDLER"));
        // Multiline indentation adjustment applied from line_text `"    "`
        assert!(exp.text.contains("\n        // file: user-service"));
        assert_eq!(exp.tabstops.len(), 3); // 1, 2, 0
        assert_eq!(exp.tabstops[0].index, 1);
        assert_eq!(exp.tabstops[0].sites.len(), 2); // primary + transformed mirror
        assert_eq!(exp.tabstops[1].index, 2);
        assert_eq!(exp.tabstops[1].choices, vec!["i32", "u64", "String"]);
        assert_eq!(exp.tabstops[2].index, 0);

        let mut session = SnippetSession::from_expanded(10, exp).unwrap();
        let (p_start, p_end) = session.active_primary_span().unwrap();
        assert_eq!(p_start, 10 + 7);
        assert_eq!(p_end, 10 + 7 + "my_handler".len());
        let edits = session.update_active_text("calc_sum", 8 - 10);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].2, "CALC_SUM");
        assert!(session.advance_tabstop());
        assert_eq!(session.active_group_ref().unwrap().index, 2);
        assert!(session.is_choice_dropdown_open());
        assert_eq!(session.select_next_choice(), Some(1));
        let choice_edits = session.apply_choice(2).unwrap();
        assert_eq!(choice_edits.len(), 1);
        assert_eq!(choice_edits[0].2, "String");
        assert!(!session.is_choice_dropdown_open());
        assert!(session.advance_tabstop()); // -> $0
        assert_eq!(session.active_group_ref().unwrap().index, 0);
        assert!(!session.advance_tabstop()); // finishes
        assert!(session.finished);
    }

    #[test]
    fn test_snippet_conditionals_case_escapes_all_variables_and_edit_op_sync() {
        let ctx = SnippetContext::from_editor(
            Some(Path::new("/repo/src/order_item.rs")),
            4,
            "  let x",
            "selected_val",
            "order_item",
            "clipboard_text",
        )
        .with_workspace(Some(Path::new("/repo")), Some("my-workspace"))
        .with_cursor_index(2)
        .with_timezone_offset(330); // +05:30

        assert_eq!(ctx.resolve_variable("WORKSPACE_NAME").as_deref(), Some("my-workspace"));
        assert_eq!(ctx.resolve_variable("WORKSPACE_FOLDER").as_deref(), Some("/repo"));
        assert_eq!(ctx.resolve_variable("CURSOR_INDEX").as_deref(), Some("2"));
        assert_eq!(ctx.resolve_variable("CURSOR_NUMBER").as_deref(), Some("3"));
        assert_eq!(
            ctx.resolve_variable("CURRENT_TIMEZONE_OFFSET").as_deref(),
            Some("+05:30")
        );
        assert!(ctx.resolve_variable("CURRENT_SECONDS_UNIX").unwrap().parse::<i64>().is_ok());
        assert_eq!(ctx.resolve_variable("RANDOM").unwrap().len(), 6);
        assert_eq!(ctx.resolve_variable("RANDOM_HEX").unwrap().len(), 6);
        assert_eq!(ctx.resolve_variable("UUID").unwrap().len(), 36);
        assert!(MONTH_NAMES.contains(&ctx.resolve_variable("CURRENT_MONTH_NAME").unwrap().as_str()));
        assert!(DAY_NAMES.contains(&ctx.resolve_variable("CURRENT_DAY_NAME").unwrap().as_str()));

        // Conditionals `${1:+if}`, `${1:?if:else}`, `${1:-default}` and `\u`/`\l`/`\U`/`\L`/`\E`
        let tpl = "${1:hello_world} | ${1/([a-z]+)_([a-z]+)/\\u$1 \\U$2\\E \\l$2/} | ${1/(.*)/${1:+SET}/} | ${2:}${2/(.*)/${1:?YES:NO}/} | ${2/(.*)/${1:-FALLBACK}/}";
        let exp = expand_snippet_with_context(tpl, &ctx);
        assert_eq!(exp.text, "hello_world | Hello WORLD world | SET | NO | FALLBACK");

        // Full edit-op mirror sync with transformed mirror BEFORE primary AND plain mirror AFTER primary
        let tpl2 = "mirror=${1/(.*)/\\U$1\\E/} primary=${1:abc} tail=$1";
        let exp2 = expand_snippet_with_context(tpl2, &SnippetContext::default());
        assert_eq!(exp2.text, "mirror=ABC primary=abc tail=abc");
        let mut buf = exp2.text.clone();
        let mut sess = SnippetSession::from_expanded(0, exp2).unwrap();
        // Primary site is `${1:abc}` (NOT the earlier transform mirror!)
        let (p_s, p_e) = sess.active_primary_span().unwrap();
        assert_eq!(&buf[p_s..p_e], "abc");
        buf.replace_range(p_s..p_e, "xyz1");
        let mirror_edits = sess
            .apply_edit_op(p_s, p_e, "xyz1", |s, e| buf[s..e].to_string())
            .unwrap();
        for (ms, me, rep) in mirror_edits {
            buf.replace_range(ms..me, &rep);
        }
        assert_eq!(buf, "mirror=XYZ1 primary=xyz1 tail=xyz1");
        // Second sequential edit proves all offsets (before & after primary) stayed synchronized
        let (p_s2, p_e2) = sess.active_primary_span().unwrap();
        assert_eq!(&buf[p_s2..p_e2], "xyz1");
        buf.replace_range(p_s2..p_e2, "ok");
        let mirror_edits2 = sess
            .apply_edit_op(p_s2, p_e2, "ok", |s, e| buf[s..e].to_string())
            .unwrap();
        for (ms, me, rep) in mirror_edits2 {
            buf.replace_range(ms..me, &rep);
        }
        assert_eq!(buf, "mirror=OK primary=ok tail=ok");
    }

    #[test]
    fn test_snippet_registry_vscode_jsonc_global_and_autocomplete() {
        let mut reg = SnippetRegistry::new();
        let count = reg
            .load_vscode_json(
                "rust",
                r##"{
                    // Line comment allowed
                    "Test Function": {
                        "prefix": ["tfn", "testfn"],
                        "body": [
                            "#[test]",
                            "fn ${1:test_name}() {",
                            "    $0",
                            "}"
                        ],
                        "description": "Create a unit test",
                    },
                }"##,
            )
            .unwrap();
        assert_eq!(count, 1);
        let global_count = reg
            .load_global_snippets_json(
                r##"{
                    "Todo Banner": {
                        "prefix": "todo",
                        "body": "$LINE_COMMENT TODO: $1",
                        "description": "Insert TODO comment"
                    },
                    "React Effect": {
                        "scope": "javascriptreact,typescriptreact",
                        "prefix": "uef",
                        "body": "useEffect(() => {\n  $0\n}, [$1]);"
                    }
                }"##,
            )
            .unwrap();
        assert_eq!(global_count, 2);

        let hits = reg.matching_prefix("rust", "tf");
        assert_eq!(hits.len(), 1);
        assert!(hits[0].body.contains("#[test]"));

        // Global snippet appears in rust completion items too
        let todo_items = reg.completion_items_for_language("rust", "to");
        assert_eq!(todo_items.len(), 1);
        assert_eq!(todo_items[0].kind, Some(CompletionItemKind::Snippet));

        // Scoped snippet appears in both javascriptreact and typescriptreact
        assert_eq!(reg.matching_prefix("javascriptreact", "uef").len(), 1);
        assert_eq!(reg.matching_prefix("typescriptreact", "uef").len(), 1);
        assert_eq!(reg.matching_prefix("python", "uef").len(), 0);

        // JSONC trailing comma followed directly by // and /* */ comments must parse cleanly
        let comment_after_comma = reg
            .load_vscode_json(
                "json",
                r##"{
                    "Trailing Comment Comma": {
                        "prefix": "tcc",
                        "body": [
                            "line1", // comment after trailing comma in array
                        ], /* block comment after trailing comma */
                    }, // line comment before closing brace
                }"##,
            )
            .unwrap();
        assert_eq!(comment_after_comma, 1);
        assert_eq!(reg.matching_prefix("json", "tcc").len(), 1);
    }

    #[test]
    fn test_snippet_session_nested_tabstops_stay_in_bounds_and_aligned() {
        // 1. Overwriting outer placeholder shrinks buffer: nested $2 collapses in-bounds
        let exp = expand_snippet_with_context("${1:foo ${2:bar}}", &SnippetContext::default());
        assert_eq!(exp.text, "foo bar");
        let mut buf = exp.text.clone();
        let mut sess = SnippetSession::from_expanded(0, exp.clone()).unwrap();
        assert_eq!(sess.active_primary_span(), Some((0, 7)));
        buf.replace_range(0..7, "x");
        let edits = sess
            .apply_edit_op(0, 7, "x", |s, e| buf[s..e].to_string())
            .unwrap();
        assert!(edits.is_empty());
        assert_eq!(sess.active_primary_span(), Some((0, 1)));
        assert!(sess.advance_tabstop());
        let (s2, e2) = sess.active_primary_span().unwrap();
        assert_eq!((s2, e2), (1, 1));
        assert_eq!(&buf[s2..e2], "");

        // 2. Inserting prefix inside outer placeholder shifts nested $2 forward
        let mut buf2 = exp.text.clone();
        let mut sess2 = SnippetSession::from_expanded(0, exp.clone()).unwrap();
        buf2.replace_range(0..0, "pre_");
        sess2
            .apply_edit_op(0, 0, "pre_", |s, e| buf2[s..e].to_string())
            .unwrap();
        assert_eq!(sess2.active_primary_span(), Some((0, 11)));
        assert!(sess2.advance_tabstop());
        let (s2b, e2b) = sess2.active_primary_span().unwrap();
        assert_eq!((s2b, e2b), (8, 11));
        assert_eq!(&buf2[s2b..e2b], "bar");

        // 3. Editing strictly inside nested $2 expands both $1 and $2
        let mut buf3 = exp.text.clone();
        let mut sess3 = SnippetSession::from_expanded(0, exp.clone()).unwrap();
        buf3.replace_range(5..6, "XYZ");
        sess3
            .apply_edit_op(5, 6, "XYZ", |s, e| buf3[s..e].to_string())
            .unwrap();
        assert_eq!(sess3.active_primary_span(), Some((0, 9)));
        assert!(sess3.advance_tabstop());
        let (s2c, e2c) = sess3.active_primary_span().unwrap();
        assert_eq!((s2c, e2c), (4, 9));
        assert_eq!(&buf3[s2c..e2c], "bXYZr");

        // 4. Direct update_active_text shrinks outer placeholder and clamps nested $2 <= new_end
        let mut sess4 = SnippetSession::from_expanded(0, exp).unwrap();
        let _ = sess4.update_active_text("x", -6);
        assert_eq!(sess4.active_primary_span(), Some((0, 1)));
        assert!(sess4.advance_tabstop());
        let (s2d, e2d) = sess4.active_primary_span().unwrap();
        assert!(s2d <= 1 && e2d <= 1);
    }
}
