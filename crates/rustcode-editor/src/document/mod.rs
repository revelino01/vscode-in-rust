//! Document management, dirty tracking, versioning, conflict detection, and file persistence.

pub mod auto_save;

pub use auto_save::{AutoSaveConfig, AutoSaveMode, AutoSaveService};

use crate::model::piece_table::PieceTable;
use encoding_rs::{
    Encoding, BIG5, EUC_JP, EUC_KR, GB18030, GBK, IBM866, ISO_2022_JP, ISO_8859_10, ISO_8859_13,
    ISO_8859_14, ISO_8859_15, ISO_8859_16, ISO_8859_2, ISO_8859_3, ISO_8859_4, ISO_8859_5,
    ISO_8859_6, ISO_8859_7, ISO_8859_8, ISO_8859_8_I, KOI8_R, KOI8_U, MACINTOSH, SHIFT_JIS,
    UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1250, WINDOWS_1251, WINDOWS_1252, WINDOWS_1253,
    WINDOWS_1254, WINDOWS_1255, WINDOWS_1256, WINDOWS_1257, WINDOWS_1258, WINDOWS_874,
    X_MAC_CYRILLIC,
};
use parking_lot::RwLock;
use rustcode_base::event::Emitter;
use rustcode_platform::fs::{
    hash_content, FileChangeEvent, FileChangeType, FileConflict, FileMetadata, FileSystemError,
    FileSystemService,
};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

/// Default maximum bytes formatted in the read-only hex viewer fallback (64 KiB -> 4,096 rows).
pub const DEFAULT_BINARY_HEX_PREVIEW_BYTES: usize = 64 * 1024;

/// Supported text encodings (40+ WHATWG / `encoding_rs` encodings) for loading and saving `TextDocument`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Utf16LeNoBom,
    Utf16BeNoBom,
    Windows1252,
    Iso8859_1,
    Iso8859_2,
    Iso8859_3,
    Iso8859_4,
    Iso8859_5,
    Iso8859_6,
    Iso8859_7,
    Iso8859_8,
    Iso8859_8I,
    Iso8859_10,
    Iso8859_13,
    Iso8859_14,
    Iso8859_15,
    Iso8859_16,
    Windows874,
    Windows1250,
    Windows1251,
    Windows1253,
    Windows1254,
    Windows1255,
    Windows1256,
    Windows1257,
    Windows1258,
    Ibm866,
    Koi8R,
    Koi8U,
    Macintosh,
    MacCyrillic,
    ShiftJis,
    EucJp,
    Iso2022Jp,
    Gbk,
    Gb18030,
    Big5,
    EucKr,
    Ascii,
}

const ALL_ENCODINGS: &[TextEncoding] = &[
    TextEncoding::Utf8,
    TextEncoding::Utf8Bom,
    TextEncoding::Utf16Le,
    TextEncoding::Utf16Be,
    TextEncoding::Utf16LeNoBom,
    TextEncoding::Utf16BeNoBom,
    TextEncoding::Windows1252,
    TextEncoding::Iso8859_1,
    TextEncoding::Iso8859_2,
    TextEncoding::Iso8859_3,
    TextEncoding::Iso8859_4,
    TextEncoding::Iso8859_5,
    TextEncoding::Iso8859_6,
    TextEncoding::Iso8859_7,
    TextEncoding::Iso8859_8,
    TextEncoding::Iso8859_8I,
    TextEncoding::Iso8859_10,
    TextEncoding::Iso8859_13,
    TextEncoding::Iso8859_14,
    TextEncoding::Iso8859_15,
    TextEncoding::Iso8859_16,
    TextEncoding::Windows874,
    TextEncoding::Windows1250,
    TextEncoding::Windows1251,
    TextEncoding::Windows1253,
    TextEncoding::Windows1254,
    TextEncoding::Windows1255,
    TextEncoding::Windows1256,
    TextEncoding::Windows1257,
    TextEncoding::Windows1258,
    TextEncoding::Ibm866,
    TextEncoding::Koi8R,
    TextEncoding::Koi8U,
    TextEncoding::Macintosh,
    TextEncoding::MacCyrillic,
    TextEncoding::ShiftJis,
    TextEncoding::EucJp,
    TextEncoding::Iso2022Jp,
    TextEncoding::Gbk,
    TextEncoding::Gb18030,
    TextEncoding::Big5,
    TextEncoding::EucKr,
    TextEncoding::Ascii,
];

impl TextEncoding {
    /// Complete list of all 43 supported text encodings.
    pub fn all() -> &'static [TextEncoding] {
        ALL_ENCODINGS
    }

    /// VS Code canonical encoding identifier (e.g. `"utf8"`, `"windows1252"`, `"shiftjis"`).
    pub fn id(&self) -> &'static str {
        match self {
            Self::Utf8 => "utf8",
            Self::Utf8Bom => "utf8bom",
            Self::Utf16Le => "utf16le",
            Self::Utf16Be => "utf16be",
            Self::Utf16LeNoBom => "utf16lenobom",
            Self::Utf16BeNoBom => "utf16benobom",
            Self::Windows1252 => "windows1252",
            Self::Iso8859_1 => "iso88591",
            Self::Iso8859_2 => "iso88592",
            Self::Iso8859_3 => "iso88593",
            Self::Iso8859_4 => "iso88594",
            Self::Iso8859_5 => "iso88595",
            Self::Iso8859_6 => "iso88596",
            Self::Iso8859_7 => "iso88597",
            Self::Iso8859_8 => "iso88598",
            Self::Iso8859_8I => "iso88598i",
            Self::Iso8859_10 => "iso885910",
            Self::Iso8859_13 => "iso885913",
            Self::Iso8859_14 => "iso885914",
            Self::Iso8859_15 => "iso885915",
            Self::Iso8859_16 => "iso885916",
            Self::Windows874 => "windows874",
            Self::Windows1250 => "windows1250",
            Self::Windows1251 => "windows1251",
            Self::Windows1253 => "windows1253",
            Self::Windows1254 => "windows1254",
            Self::Windows1255 => "windows1255",
            Self::Windows1256 => "windows1256",
            Self::Windows1257 => "windows1257",
            Self::Windows1258 => "windows1258",
            Self::Ibm866 => "cp866",
            Self::Koi8R => "koi8r",
            Self::Koi8U => "koi8u",
            Self::Macintosh => "macroman",
            Self::MacCyrillic => "maccyrillic",
            Self::ShiftJis => "shiftjis",
            Self::EucJp => "eucjp",
            Self::Iso2022Jp => "iso2022jp",
            Self::Gbk => "gbk",
            Self::Gb18030 => "gb18030",
            Self::Big5 => "big5",
            Self::EucKr => "euckr",
            Self::Ascii => "ascii",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 with BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Utf16LeNoBom => "UTF-16 LE (no BOM)",
            Self::Utf16BeNoBom => "UTF-16 BE (no BOM)",
            Self::Windows1252 => "Windows-1252",
            Self::Iso8859_1 => "ISO 8859-1",
            Self::Iso8859_2 => "ISO 8859-2",
            Self::Iso8859_3 => "ISO 8859-3",
            Self::Iso8859_4 => "ISO 8859-4",
            Self::Iso8859_5 => "ISO 8859-5",
            Self::Iso8859_6 => "ISO 8859-6",
            Self::Iso8859_7 => "ISO 8859-7",
            Self::Iso8859_8 => "ISO 8859-8",
            Self::Iso8859_8I => "ISO 8859-8-I",
            Self::Iso8859_10 => "ISO 8859-10",
            Self::Iso8859_13 => "ISO 8859-13",
            Self::Iso8859_14 => "ISO 8859-14",
            Self::Iso8859_15 => "ISO 8859-15",
            Self::Iso8859_16 => "ISO 8859-16",
            Self::Windows874 => "Windows-874",
            Self::Windows1250 => "Windows-1250",
            Self::Windows1251 => "Windows-1251",
            Self::Windows1253 => "Windows-1253",
            Self::Windows1254 => "Windows-1254",
            Self::Windows1255 => "Windows-1255",
            Self::Windows1256 => "Windows-1256",
            Self::Windows1257 => "Windows-1257",
            Self::Windows1258 => "Windows-1258",
            Self::Ibm866 => "DOS (CP 866)",
            Self::Koi8R => "KOI8-R",
            Self::Koi8U => "KOI8-U",
            Self::Macintosh => "Mac OS Roman",
            Self::MacCyrillic => "Mac OS Cyrillic",
            Self::ShiftJis => "Shift JIS",
            Self::EucJp => "EUC-JP",
            Self::Iso2022Jp => "ISO-2022-JP",
            Self::Gbk => "GBK",
            Self::Gb18030 => "GB 18030",
            Self::Big5 => "Big5",
            Self::EucKr => "EUC-KR",
            Self::Ascii => "US-ASCII",
        }
    }

    pub fn from_encoding_rs(enc: &'static Encoding) -> Self {
        if enc == UTF_8 {
            Self::Utf8
        } else if enc == UTF_16LE {
            Self::Utf16Le
        } else if enc == UTF_16BE {
            Self::Utf16Be
        } else if enc == WINDOWS_1252 {
            Self::Windows1252
        } else if enc == ISO_8859_2 {
            Self::Iso8859_2
        } else if enc == ISO_8859_3 {
            Self::Iso8859_3
        } else if enc == ISO_8859_4 {
            Self::Iso8859_4
        } else if enc == ISO_8859_5 {
            Self::Iso8859_5
        } else if enc == ISO_8859_6 {
            Self::Iso8859_6
        } else if enc == ISO_8859_7 {
            Self::Iso8859_7
        } else if enc == ISO_8859_8 {
            Self::Iso8859_8
        } else if enc == ISO_8859_8_I {
            Self::Iso8859_8I
        } else if enc == ISO_8859_10 {
            Self::Iso8859_10
        } else if enc == ISO_8859_13 {
            Self::Iso8859_13
        } else if enc == ISO_8859_14 {
            Self::Iso8859_14
        } else if enc == ISO_8859_15 {
            Self::Iso8859_15
        } else if enc == ISO_8859_16 {
            Self::Iso8859_16
        } else if enc == WINDOWS_874 {
            Self::Windows874
        } else if enc == WINDOWS_1250 {
            Self::Windows1250
        } else if enc == WINDOWS_1251 {
            Self::Windows1251
        } else if enc == WINDOWS_1253 {
            Self::Windows1253
        } else if enc == WINDOWS_1254 {
            Self::Windows1254
        } else if enc == WINDOWS_1255 {
            Self::Windows1255
        } else if enc == WINDOWS_1256 {
            Self::Windows1256
        } else if enc == WINDOWS_1257 {
            Self::Windows1257
        } else if enc == WINDOWS_1258 {
            Self::Windows1258
        } else if enc == IBM866 {
            Self::Ibm866
        } else if enc == KOI8_R {
            Self::Koi8R
        } else if enc == KOI8_U {
            Self::Koi8U
        } else if enc == MACINTOSH {
            Self::Macintosh
        } else if enc == X_MAC_CYRILLIC {
            Self::MacCyrillic
        } else if enc == SHIFT_JIS {
            Self::ShiftJis
        } else if enc == EUC_JP {
            Self::EucJp
        } else if enc == ISO_2022_JP {
            Self::Iso2022Jp
        } else if enc == GBK {
            Self::Gbk
        } else if enc == GB18030 {
            Self::Gb18030
        } else if enc == BIG5 {
            Self::Big5
        } else if enc == EUC_KR {
            Self::EucKr
        } else {
            Self::Utf8
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        let trimmed = label.trim();
        let norm = trimmed
            .to_ascii_lowercase()
            .replace(['_', '-', ' ', '(', ')'], "");
        match norm.as_str() {
            "utf8" => return Some(Self::Utf8),
            "utf8bom" | "utf8withbom" => return Some(Self::Utf8Bom),
            "utf16le" | "utf16lebom" => return Some(Self::Utf16Le),
            "utf16be" | "utf16bebom" => return Some(Self::Utf16Be),
            "utf16lenobom" => return Some(Self::Utf16LeNoBom),
            "utf16benobom" => return Some(Self::Utf16BeNoBom),
            "windows1252" | "cp1252" | "win1252" => return Some(Self::Windows1252),
            "iso88591" | "latin1" => return Some(Self::Iso8859_1),
            "iso88592" | "latin2" => return Some(Self::Iso8859_2),
            "iso88593" | "latin3" => return Some(Self::Iso8859_3),
            "iso88594" | "latin4" => return Some(Self::Iso8859_4),
            "iso88595" => return Some(Self::Iso8859_5),
            "iso88596" => return Some(Self::Iso8859_6),
            "iso88597" => return Some(Self::Iso8859_7),
            "iso88598" => return Some(Self::Iso8859_8),
            "iso88598i" => return Some(Self::Iso8859_8I),
            "iso885910" | "latin6" => return Some(Self::Iso8859_10),
            "iso885913" => return Some(Self::Iso8859_13),
            "iso885914" => return Some(Self::Iso8859_14),
            "iso885915" | "latin9" => return Some(Self::Iso8859_15),
            "iso885916" => return Some(Self::Iso8859_16),
            "windows874" | "cp874" | "iso885911" | "tis620" => return Some(Self::Windows874),
            "windows1250" | "cp1250" | "win1250" => return Some(Self::Windows1250),
            "windows1251" | "cp1251" | "win1251" => return Some(Self::Windows1251),
            "windows1253" | "cp1253" | "win1253" => return Some(Self::Windows1253),
            "windows1254" | "cp1254" | "win1254" | "iso88599" => return Some(Self::Windows1254),
            "windows1255" | "cp1255" | "win1255" => return Some(Self::Windows1255),
            "windows1256" | "cp1256" | "win1256" => return Some(Self::Windows1256),
            "windows1257" | "cp1257" | "win1257" => return Some(Self::Windows1257),
            "windows1258" | "cp1258" | "win1258" => return Some(Self::Windows1258),
            "ibm866" | "cp866" | "doscp866" | "866" => return Some(Self::Ibm866),
            "koi8r" => return Some(Self::Koi8R),
            "koi8u" => return Some(Self::Koi8U),
            "macintosh" | "macroman" | "macosroman" => return Some(Self::Macintosh),
            "xmaccyrillic" | "maccyrillic" | "macoscyrillic" => return Some(Self::MacCyrillic),
            "shiftjis" | "sjis" | "cp932" | "windows31j" => return Some(Self::ShiftJis),
            "eucjp" => return Some(Self::EucJp),
            "iso2022jp" => return Some(Self::Iso2022Jp),
            "gbk" | "gb2312" | "cp936" => return Some(Self::Gbk),
            "gb18030" => return Some(Self::Gb18030),
            "big5" | "cp950" | "big5hkscs" => return Some(Self::Big5),
            "euckr" | "cp949" | "ksc5601" => return Some(Self::EucKr),
            "ascii" | "usascii" => return Some(Self::Ascii),
            _ => {}
        }
        Encoding::for_label(trimmed.as_bytes()).map(Self::from_encoding_rs)
    }

    pub fn has_bom(&self) -> bool {
        matches!(self, Self::Utf8Bom | Self::Utf16Le | Self::Utf16Be)
    }

    pub fn is_utf16(&self) -> bool {
        matches!(
            self,
            Self::Utf16Le | Self::Utf16Be | Self::Utf16LeNoBom | Self::Utf16BeNoBom
        )
    }

    pub fn to_encoding_rs(&self) -> &'static Encoding {
        match self {
            Self::Utf8 | Self::Utf8Bom | Self::Ascii => UTF_8,
            Self::Utf16Le | Self::Utf16LeNoBom => UTF_16LE,
            Self::Utf16Be | Self::Utf16BeNoBom => UTF_16BE,
            Self::Windows1252 | Self::Iso8859_1 => WINDOWS_1252,
            Self::Iso8859_2 => ISO_8859_2,
            Self::Iso8859_3 => ISO_8859_3,
            Self::Iso8859_4 => ISO_8859_4,
            Self::Iso8859_5 => ISO_8859_5,
            Self::Iso8859_6 => ISO_8859_6,
            Self::Iso8859_7 => ISO_8859_7,
            Self::Iso8859_8 => ISO_8859_8,
            Self::Iso8859_8I => ISO_8859_8_I,
            Self::Iso8859_10 => ISO_8859_10,
            Self::Iso8859_13 => ISO_8859_13,
            Self::Iso8859_14 => ISO_8859_14,
            Self::Iso8859_15 => ISO_8859_15,
            Self::Iso8859_16 => ISO_8859_16,
            Self::Windows874 => WINDOWS_874,
            Self::Windows1250 => WINDOWS_1250,
            Self::Windows1251 => WINDOWS_1251,
            Self::Windows1253 => WINDOWS_1253,
            Self::Windows1254 => WINDOWS_1254,
            Self::Windows1255 => WINDOWS_1255,
            Self::Windows1256 => WINDOWS_1256,
            Self::Windows1257 => WINDOWS_1257,
            Self::Windows1258 => WINDOWS_1258,
            Self::Ibm866 => IBM866,
            Self::Koi8R => KOI8_R,
            Self::Koi8U => KOI8_U,
            Self::Macintosh => MACINTOSH,
            Self::MacCyrillic => X_MAC_CYRILLIC,
            Self::ShiftJis => SHIFT_JIS,
            Self::EucJp => EUC_JP,
            Self::Iso2022Jp => ISO_2022_JP,
            Self::Gbk => GBK,
            Self::Gb18030 => GB18030,
            Self::Big5 => BIG5,
            Self::EucKr => EUC_KR,
        }
    }

    /// Encode UTF-8 string content into raw file bytes using this encoding.
    pub fn encode(&self, text: &str) -> Vec<u8> {
        match self {
            Self::Utf8 => text.as_bytes().to_vec(),
            Self::Utf8Bom => {
                let mut out = Vec::with_capacity(3 + text.len());
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
                out.extend_from_slice(text.as_bytes());
                out
            }
            Self::Utf16Le => {
                let mut out = Vec::with_capacity(2 + text.len() * 2);
                out.extend_from_slice(&[0xFF, 0xFE]);
                for u in text.encode_utf16() {
                    out.extend_from_slice(&u.to_le_bytes());
                }
                out
            }
            Self::Utf16Be => {
                let mut out = Vec::with_capacity(2 + text.len() * 2);
                out.extend_from_slice(&[0xFE, 0xFF]);
                for u in text.encode_utf16() {
                    out.extend_from_slice(&u.to_be_bytes());
                }
                out
            }
            Self::Utf16LeNoBom => {
                let mut out = Vec::with_capacity(text.len() * 2);
                for u in text.encode_utf16() {
                    out.extend_from_slice(&u.to_le_bytes());
                }
                out
            }
            Self::Utf16BeNoBom => {
                let mut out = Vec::with_capacity(text.len() * 2);
                for u in text.encode_utf16() {
                    out.extend_from_slice(&u.to_be_bytes());
                }
                out
            }
            Self::Iso8859_1 => text
                .chars()
                .map(|c| {
                    let cp = c as u32;
                    if cp <= 0xFF {
                        cp as u8
                    } else {
                        b'?'
                    }
                })
                .collect(),
            Self::Ascii => text
                .chars()
                .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
                .collect(),
            other => encode_without_entities(other.to_encoding_rs(), text, |_| {}),
        }
    }

    /// Encode `text`, or report the characters this encoding cannot store.
    ///
    /// Saving must never change the text silently: [`Self::encode`] writes `?` for such
    /// characters (never HTML numeric entities), so callers that save use this instead.
    pub fn try_encode(&self, text: &str) -> Result<Vec<u8>, UnencodableText> {
        let mut first = None;
        let mut count = 0usize;
        let mut note = |c: char| {
            first.get_or_insert(c);
            count += 1;
        };
        let bytes = match self {
            Self::Iso8859_1 => {
                text.chars().filter(|c| (*c as u32) > 0xFF).for_each(&mut note);
                self.encode(text)
            }
            Self::Ascii => {
                text.chars().filter(|c| !c.is_ascii()).for_each(&mut note);
                self.encode(text)
            }
            Self::Utf8
            | Self::Utf8Bom
            | Self::Utf16Le
            | Self::Utf16Be
            | Self::Utf16LeNoBom
            | Self::Utf16BeNoBom => self.encode(text),
            other => encode_without_entities(other.to_encoding_rs(), text, &mut note),
        };
        match first {
            None => Ok(bytes),
            Some(first) => Err(UnencodableText {
                encoding: *self,
                first,
                count,
                path: None,
            }),
        }
    }

    /// Whether every character of `text` can be stored in this encoding.
    pub fn can_encode(&self, text: &str) -> bool {
        self.try_encode(text).is_ok()
    }

    /// Decode raw file bytes into UTF-8 text and detected/applied `TextEncoding`.
    /// Auto-guessing (`files.autoGuessEncoding`) is enabled by default for compatibility.
    /// Rejects binary files (containing NUL bytes, except valid UTF-16) and malformed byte sequences cleanly.
    pub fn decode(
        bytes: &[u8],
        hint: Option<TextEncoding>,
    ) -> Result<(String, TextEncoding), FileSystemError> {
        Self::decode_with_options(bytes, hint, true)
    }

    /// Decode raw file bytes with explicit control over `files.autoGuessEncoding`.
    pub fn decode_with_options(
        bytes: &[u8],
        hint: Option<TextEncoding>,
        auto_guess_encoding: bool,
    ) -> Result<(String, TextEncoding), FileSystemError> {
        // 1. Check explicit BOM first
        if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
            let payload = &bytes[bom_len..];
            if enc == UTF_8 {
                if payload.contains(&0) {
                    return Err(binary_file_error());
                }
                let text = std::str::from_utf8(payload).map_err(|_| {
                    FileSystemError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Invalid UTF-8 bytes after UTF-8 BOM",
                    ))
                })?;
                return Ok((text.to_string(), TextEncoding::Utf8Bom));
            }
            if enc == UTF_16LE || enc == UTF_16BE {
                let decoded = decode_utf16_strict(enc, payload)?;
                let detected = if enc == UTF_16LE {
                    TextEncoding::Utf16Le
                } else {
                    TextEncoding::Utf16Be
                };
                return Ok((decoded, detected));
            }
        }

        // 2. Explicit UTF-16 hint without BOM
        if let Some(enc_hint) = hint.filter(|e| e.is_utf16()) {
            let decoded = decode_utf16_strict(enc_hint.to_encoding_rs(), bytes)?;
            return Ok((decoded, enc_hint));
        }

        // 3. BOM-less UTF-16 LE / BE detection when NUL bytes are present
        if hint.is_none() && bytes.contains(&0) {
            if let Some((decoded, enc)) = detect_bomless_utf16(bytes) {
                return Ok((decoded, enc));
            }
            return Err(binary_file_error());
        }

        // 4. Reject binary files containing NUL bytes
        if bytes.contains(&0) {
            return Err(binary_file_error());
        }

        // 5. Explicit non-UTF-16 encoding hint
        if let Some(enc_hint) = hint {
            return decode_with_explicit_encoding(bytes, enc_hint);
        }

        // 6. Strict UTF-8 check first (with ISO-2022-JP escape check because ISO-2022-JP is pure 7-bit ASCII!)
        if auto_guess_encoding && looks_like_iso2022_jp(bytes) {
            if let Some(cow) =
                ISO_2022_JP.decode_without_bom_handling_and_without_replacement(bytes)
            {
                return Ok((cow.into_owned(), TextEncoding::Iso2022Jp));
            }
        }

        if let Ok(text) = std::str::from_utf8(bytes) {
            return Ok((text.to_string(), TextEncoding::Utf8));
        }

        // 7. When `files.autoGuessEncoding` is false, fall back to Windows-1252 rather than a
        // lossy UTF-8 decode. Every byte maps to one char and back, so editing and saving a
        // Latin-1 (or any other non-UTF-8) file never rewrites bytes the user did not touch.
        // The status bar shows the encoding and "Reopen with Encoding" can pick another.
        if !auto_guess_encoding {
            let (cow, _) = TextEncoding::Windows1252
                .to_encoding_rs()
                .decode_without_bom_handling(bytes);
            return Ok((cow.into_owned(), TextEncoding::Windows1252));
        }

        // 8. `files.autoGuessEncoding` heuristic across CJK and single-byte encodings
        let guessed = Self::guess_encoding(bytes).unwrap_or(TextEncoding::Windows1252);
        let (cow, _) = guessed.to_encoding_rs().decode_without_bom_handling(bytes);
        Ok((cow.into_owned(), guessed))
    }

    /// Heuristic encoding detector (`files.autoGuessEncoding`).
    /// Returns `None` if `bytes` appear to be binary.
    pub fn guess_encoding(bytes: &[u8]) -> Option<TextEncoding> {
        if let Some((enc, _)) = Encoding::for_bom(bytes) {
            if enc == UTF_8 {
                return Some(TextEncoding::Utf8Bom);
            }
            if enc == UTF_16LE {
                return Some(TextEncoding::Utf16Le);
            }
            if enc == UTF_16BE {
                return Some(TextEncoding::Utf16Be);
            }
        }
        if bytes.contains(&0) {
            return detect_bomless_utf16(bytes).map(|(_, enc)| enc);
        }
        if looks_like_iso2022_jp(bytes) {
            return Some(TextEncoding::Iso2022Jp);
        }
        if std::str::from_utf8(bytes).is_ok() {
            return Some(TextEncoding::Utf8);
        }

        // Probe multi-byte CJK encodings with strict (replacement-free) decoding and script scoring.
        let mut best_cjk: Option<(i32, TextEncoding)> = None;
        for enc in [
            TextEncoding::ShiftJis,
            TextEncoding::EucJp,
            TextEncoding::EucKr,
            TextEncoding::Gb18030,
            TextEncoding::Big5,
        ] {
            if let Some(decoded) = enc
                .to_encoding_rs()
                .decode_without_bom_handling_and_without_replacement(bytes)
            {
                let score = score_cjk_candidate(enc, bytes, &decoded);
                if score > 0 && best_cjk.is_none_or(|(best_s, _)| score > best_s) {
                    best_cjk = Some((score, enc));
                }
            }
        }
        if let Some((_, enc)) = best_cjk {
            return Some(enc);
        }

        // Probe single-byte script distributions (Cyrillic Windows-1251 vs KOI8-R vs Western Windows-1252).
        if let Some(sb_enc) = guess_single_byte_encoding(bytes) {
            return Some(sb_enc);
        }

        Some(TextEncoding::Windows1252)
    }
}

fn decode_utf16_strict(
    enc: &'static Encoding,
    payload: &[u8],
) -> Result<String, FileSystemError> {
    if !payload.len().is_multiple_of(2) {
        return Err(FileSystemError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid UTF-16 byte length (odd number of bytes)",
        )));
    }
    let Some(cow) = enc.decode_without_bom_handling_and_without_replacement(payload) else {
        return Err(FileSystemError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid UTF-16 surrogate sequence",
        )));
    };
    if cow.contains('\0') {
        return Err(binary_file_error());
    }
    Ok(cow.into_owned())
}

fn decode_with_explicit_encoding(
    bytes: &[u8],
    enc_hint: TextEncoding,
) -> Result<(String, TextEncoding), FileSystemError> {
    match enc_hint {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => {
            let text = std::str::from_utf8(bytes).map_err(|_| {
                FileSystemError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Invalid UTF-8 file content",
                ))
            })?;
            Ok((text.to_string(), enc_hint))
        }
        TextEncoding::Ascii => {
            if !bytes.is_ascii() {
                return Err(FileSystemError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Invalid US-ASCII file content",
                )));
            }
            let text = std::str::from_utf8(bytes).unwrap_or_default().to_string();
            Ok((text, TextEncoding::Ascii))
        }
        TextEncoding::Iso8859_1 => {
            let text: String = bytes.iter().map(|&b| b as char).collect();
            Ok((text, TextEncoding::Iso8859_1))
        }
        TextEncoding::ShiftJis
        | TextEncoding::EucJp
        | TextEncoding::Iso2022Jp
        | TextEncoding::Gbk
        | TextEncoding::Gb18030
        | TextEncoding::Big5
        | TextEncoding::EucKr => {
            let Some(cow) = enc_hint
                .to_encoding_rs()
                .decode_without_bom_handling_and_without_replacement(bytes)
            else {
                return Err(FileSystemError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("Invalid {} byte sequence", enc_hint.label()),
                )));
            };
            Ok((cow.into_owned(), enc_hint))
        }
        other => {
            let (cow, _) = other.to_encoding_rs().decode_without_bom_handling(bytes);
            Ok((cow.into_owned(), other))
        }
    }
}

fn is_printable_ascii_or_ws(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | b'\r' | 0x20..=0x7E)
}

fn detect_bomless_utf16(bytes: &[u8]) -> Option<(String, TextEncoding)> {
    if bytes.len() < 4 || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let sample_len = bytes.len().min(4096) & !1;
    let pairs = sample_len / 2;
    let mut le_ascii = 0usize;
    let mut be_ascii = 0usize;
    let mut even_nuls = 0usize;
    let mut odd_nuls = 0usize;

    for &[b0, b1] in bytes[..sample_len].as_chunks::<2>().0 {
        if b0 == 0 && b1 == 0 {
            return None;
        }
        if b0 == 0 {
            even_nuls += 1;
            if is_printable_ascii_or_ws(b1) {
                be_ascii += 1;
            }
        }
        if b1 == 0 {
            odd_nuls += 1;
            if is_printable_ascii_or_ws(b0) {
                le_ascii += 1;
            }
        }
    }

    let validate = |enc: &'static Encoding, out_enc: TextEncoding| -> Option<(String, TextEncoding)> {
        let cow = enc.decode_without_bom_handling_and_without_replacement(bytes)?;
        if cow.contains('\0') {
            return None;
        }
        let mut total_chars = 0usize;
        let mut bad_ctrl = 0usize;
        for ch in cow.chars().take(2048) {
            total_chars += 1;
            if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') {
                bad_ctrl += 1;
            }
        }
        if total_chars == 0 || bad_ctrl * 50 > total_chars {
            return None;
        }
        Some((cow.into_owned(), out_enc))
    };

    if le_ascii * 10 >= pairs * 6 && odd_nuls >= le_ascii && even_nuls * 10 <= pairs {
        if let Some(res) = validate(UTF_16LE, TextEncoding::Utf16LeNoBom) {
            return Some(res);
        }
    }
    if be_ascii * 10 >= pairs * 6 && even_nuls >= be_ascii && odd_nuls * 10 <= pairs {
        if let Some(res) = validate(UTF_16BE, TextEncoding::Utf16BeNoBom) {
            return Some(res);
        }
    }
    None
}

fn looks_like_iso2022_jp(bytes: &[u8]) -> bool {
    bytes.windows(3).any(|w| {
        w == b"\x1B$B" || w == b"\x1B$@" || w == b"\x1B(J" || w == b"\x1B(I"
    })
}

fn count_shift_jis_sequences(raw: &[u8]) -> (i32, i32, i32) {
    // Returns (kana_pairs, level1_kanji_pairs, halfwidth_kana_low)
    let sample = &raw[..raw.len().min(8192)];
    let mut kana_pairs = 0i32;
    let mut level1_kanji_pairs = 0i32;
    let mut halfwidth_kana_low = 0i32;
    let mut i = 0usize;
    while i < sample.len() {
        let b = sample[i];
        if b < 0x80 {
            i += 1;
        } else if (0xA1..=0xDF).contains(&b) {
            if (0xA6..=0xBF).contains(&b) {
                halfwidth_kana_low += 1;
            }
            i += 1;
        } else if ((0x81..=0x9F).contains(&b) || (0xE0..=0xFC).contains(&b))
            && i + 1 < sample.len()
        {
            let b2 = sample[i + 1];
            if (b == 0x82 && (0x9F..=0xF1).contains(&b2))
                || (b == 0x83 && (0x40..=0x96).contains(&b2))
            {
                kana_pairs += 1;
            } else if (0x88..=0x9F).contains(&b)
                && ((0x40..=0x7E).contains(&b2) || (0x80..=0xFC).contains(&b2))
            {
                level1_kanji_pairs += 1;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    (kana_pairs, level1_kanji_pairs, halfwidth_kana_low)
}

fn count_euc_jp_kana_pairs(raw: &[u8]) -> i32 {
    let sample = &raw[..raw.len().min(8192)];
    let mut kana = 0i32;
    let mut i = 0usize;
    while i < sample.len() {
        let b = sample[i];
        if b < 0x80 {
            i += 1;
        } else if b == 0x8E && i + 1 < sample.len() {
            i += 2;
        } else if b == 0x8F && i + 2 < sample.len() {
            i += 3;
        } else if i + 1 < sample.len() {
            let b2 = sample[i + 1];
            if (b == 0xA4 || b == 0xA5) && (0xA1..=0xFE).contains(&b2) {
                kana += 1;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    kana
}

fn count_euc_kr_hangul_pairs(raw: &[u8]) -> (i32, i32) {
    // Standard KS X 1001 Hangul syllables live in lead 0xB0..=0xC8 + trail 0xA1..=0xFE.
    // CP949 / UHC extended Hangul (lead 0x81..=0xA0 or trail < 0xA1) overlaps heavily
    // with Shift-JIS primary lead bytes (0x81..=0x9F) and ASCII trail bytes.
    let sample = &raw[..raw.len().min(8192)];
    let mut ks_hangul = 0i32;
    let mut uhc_hangul = 0i32;
    let mut i = 0usize;
    while i < sample.len() {
        let b = sample[i];
        if b < 0x80 {
            i += 1;
        } else if i + 1 < sample.len() {
            let b2 = sample[i + 1];
            if (0xB0..=0xC8).contains(&b) && (0xA1..=0xFE).contains(&b2) {
                ks_hangul += 1;
            } else if (0x81..=0xA0).contains(&b)
                || ((0xA1..=0xC6).contains(&b) && b2 < 0xA1)
            {
                uhc_hangul += 1;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    (ks_hangul, uhc_hangul)
}

fn count_gb2312_hanzi_pairs(raw: &[u8]) -> (i32, i32) {
    // Returns (gb2312_common_hanzi, gbk_ext_pairs)
    let sample = &raw[..raw.len().min(8192)];
    let mut gb2312 = 0i32;
    let mut gbk_ext = 0i32;
    let mut i = 0usize;
    while i < sample.len() {
        let b = sample[i];
        if b < 0x80 {
            i += 1;
        } else if i + 1 < sample.len() {
            let b2 = sample[i + 1];
            if (0xB0..=0xF7).contains(&b) && (0xA1..=0xFE).contains(&b2) {
                gb2312 += 1;
            } else if (0x81..=0xFE).contains(&b) && (0x40..=0xFE).contains(&b2) && b2 != 0x7F {
                gbk_ext += 1;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    (gb2312, gbk_ext)
}

fn count_big5_low_trail_pairs(raw: &[u8]) -> i32 {
    let sample = &raw[..raw.len().min(8192)];
    let mut count = 0i32;
    let mut i = 0usize;
    while i < sample.len() {
        let b = sample[i];
        if b < 0x80 {
            i += 1;
        } else if i + 1 < sample.len() {
            let b2 = sample[i + 1];
            if (0xA1..=0xF9).contains(&b) && (0x40..=0x7E).contains(&b2) {
                count += 1;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    count
}

fn score_cjk_candidate(enc: TextEncoding, raw: &[u8], decoded: &str) -> i32 {
    let mut hiragana_katakana = 0i32;
    let mut halfwidth_katakana = 0i32;
    let mut cjk_ideographs = 0i32;
    let mut hangul = 0i32;
    let mut cjk_punct = 0i32;
    let mut control_penalty = 0i32;

    for c in decoded.chars().take(4096) {
        match c {
            '\u{3040}'..='\u{30FF}' => hiragana_katakana += 1,
            '\u{FF66}'..='\u{FF9F}' => halfwidth_katakana += 1,
            '\u{4E00}'..='\u{9FFF}' => cjk_ideographs += 1,
            '\u{AC00}'..='\u{D7AF}' => hangul += 1,
            '\u{3000}'..='\u{303F}' | '\u{FF01}'..='\u{FF60}' => cjk_punct += 1,
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => control_penalty += 20,
            _ => {}
        }
    }

    match enc {
        TextEncoding::ShiftJis => {
            let (kana_pairs, level1_kanji_pairs, halfwidth_kana_low) =
                count_shift_jis_sequences(raw);
            let valid_halfwidth_only = halfwidth_katakana >= 2
                && halfwidth_kana_low > 0
                && !matches!(
                    guess_single_byte_encoding(raw),
                    Some(TextEncoding::Koi8R | TextEncoding::Windows1251)
                );
            if !looks_like_shift_jis(raw, decoded) && !valid_halfwidth_only {
                return 0;
            }
            let other_kanji = (cjk_ideographs - level1_kanji_pairs).max(0);
            if hiragana_katakana > 0 || kana_pairs > 0 {
                hiragana_katakana * 18
                    + level1_kanji_pairs * 10
                    + other_kanji * 4
                    + halfwidth_katakana * 4
                    + cjk_punct * 3
                    - control_penalty
            } else if level1_kanji_pairs >= 2 {
                level1_kanji_pairs * 10
                    + other_kanji * 4
                    + halfwidth_katakana * 4
                    + cjk_punct * 3
                    - control_penalty
            } else if cjk_ideographs >= 2 && looks_like_shift_jis(raw, decoded) {
                cjk_ideographs * 4 + halfwidth_katakana * 4 + cjk_punct * 3 - control_penalty
            } else if valid_halfwidth_only {
                halfwidth_katakana * 4 + cjk_punct * 2 - control_penalty
            } else {
                0
            }
        }
        TextEncoding::EucJp => {
            let euc_kana = count_euc_jp_kana_pairs(raw);
            if euc_kana == 0 && hiragana_katakana == 0 {
                return 0;
            }
            hiragana_katakana * 18 + cjk_ideographs * 4 + cjk_punct * 2 - control_penalty
        }
        TextEncoding::EucKr => {
            let (ks_hangul, uhc_hangul) = count_euc_kr_hangul_pairs(raw);
            if hangul < 2 || ks_hangul == 0 || ks_hangul < uhc_hangul || cjk_ideographs >= ks_hangul
            {
                return 0;
            }
            ks_hangul * 16 + uhc_hangul * 3 + cjk_punct * 2 - cjk_ideographs * 4 - control_penalty
        }
        TextEncoding::Gb18030 => {
            if cjk_ideographs < 2 {
                return 0;
            }
            let (gb2312, gbk_ext) = count_gb2312_hanzi_pairs(raw);
            // Prefer GB18030 for standard GB2312 Simplified Chinese when no kana/hangul dominate
            gb2312 * 8 + gbk_ext * 2 + cjk_punct * 2 - control_penalty
        }
        TextEncoding::Big5 => {
            if cjk_ideographs < 2 {
                return 0;
            }
            // Aligned Big5 pairs with lead 0xA1..=0xF9 and low trail 0x40..=0x7E
            let low_trail_pairs = count_big5_low_trail_pairs(raw);
            if low_trail_pairs > 0 {
                cjk_ideographs * 10 + 12 + cjk_punct - control_penalty
            } else {
                cjk_ideographs * 5 + cjk_punct - control_penalty
            }
        }
        _ => 0,
    }
}

fn guess_single_byte_encoding(bytes: &[u8]) -> Option<TextEncoding> {
    let sample = &bytes[..bytes.len().min(4096)];
    let high_bytes: Vec<u8> = sample.iter().copied().filter(|&b| b >= 0x80).collect();
    if high_bytes.len() < 4 {
        return None;
    }

    // Count consecutive runs of high bytes (Cyrillic/Greek/Hebrew/Arabic words form long
    // runs of bytes >= 0xC0, whereas Western Latin-1/1252 has isolated accented bytes).
    let mut in_run = 0usize;
    let mut high_in_runs = 0usize;
    for &b in sample {
        if b >= 0x80 {
            in_run += 1;
        } else {
            if in_run >= 3 {
                high_in_runs += in_run;
            }
            in_run = 0;
        }
    }
    if in_run >= 3 {
        high_in_runs += in_run;
    }

    if high_in_runs * 10 < high_bytes.len() * 6 {
        return None;
    }

    // Score Cyrillic Windows-1251 vs KOI8-R by lowercase frequent Russian letter density.
    let mut win1251_score = 0usize;
    let mut koi8r_score = 0usize;
    for &b in &high_bytes {
        // Common Russian lowercase letters (о, е, а, и, н, т, с, р, в, л) in Windows-1251
        if matches!(b, 0xEE | 0xE5 | 0xE0 | 0xE8 | 0xED | 0xF2 | 0xF1 | 0xF0 | 0xE2 | 0xEB) {
            win1251_score += 2;
        } else if (0xE0..=0xFF).contains(&b) {
            win1251_score += 1;
        }
        // Common Russian lowercase letters in KOI8-R (0xC0..=0xDF)
        if matches!(b, 0xCF | 0xC5 | 0xC1 | 0xC9 | 0xCE | 0xD4 | 0xD3 | 0xD2 | 0xD7 | 0xCC) {
            koi8r_score += 2;
        } else if (0xC0..=0xDF).contains(&b) {
            koi8r_score += 1;
        }
    }

    if win1251_score > koi8r_score && win1251_score * 10 >= high_bytes.len() * 12 {
        return Some(TextEncoding::Windows1251);
    }
    if koi8r_score > win1251_score && koi8r_score * 10 >= high_bytes.len() * 12 {
        return Some(TextEncoding::Koi8R);
    }

    None
}

fn binary_file_error() -> FileSystemError {
    FileSystemError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "Binary file detected (contains NUL bytes)",
    ))
}

/// Format raw binary bytes into a readable read-only hexadecimal + ASCII dump.
/// Output is bounded to `max_bytes` (with a trailing truncation notice when exceeded)
/// so huge binary files never cause unbounded allocations.
pub fn format_hex_dump(bytes: &[u8], max_bytes: usize) -> String {
    let limit = bytes.len().min(max_bytes);
    let rows = limit.div_ceil(16);
    let mut out = String::with_capacity(rows * 78 + 96);

    for row in 0..rows {
        let base = row * 16;
        let end = (base + 16).min(limit);
        let slice = &bytes[base..end];
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{base:08x}  ");
        for i in 0..16 {
            if i == 8 {
                out.push(' ');
            }
            if let Some(&b) = slice.get(i) {
                let _ = write!(&mut out, "{b:02x} ");
            } else {
                out.push_str("   ");
            }
        }
        out.push_str(" |");
        for &b in slice {
            if (0x20..=0x7E).contains(&b) {
                out.push(b as char);
            } else {
                out.push('.');
            }
        }
        out.push('|');
        if row + 1 < rows || bytes.len() > limit {
            out.push('\n');
        }
    }

    if bytes.len() > limit {
        use std::fmt::Write as _;
        let _ = write!(
            &mut out,
            "... ({} more bytes omitted; total {} bytes, read-only binary hex view)",
            bytes.len() - limit,
            bytes.len()
        );
    }

    out
}

fn looks_like_shift_jis(raw: &[u8], decoded: &str) -> bool {
    let has_jis_primary_lead = raw.iter().any(|&b| (0x81..=0x9F).contains(&b));
    let has_kana_or_cjk = decoded.chars().any(|c| {
        ('\u{3040}'..='\u{30FF}').contains(&c) || ('\u{4E00}'..='\u{9FFF}').contains(&c)
    });
    // Windows-1252 single-byte sequences with 0xE0..0xFF followed by ASCII letters can
    // accidentally match Shift-JIS Level-2 kanji; require primary JIS lead bytes (0x81..0x9F)
    // or kana output to pick Shift-JIS automatically.
    has_jis_primary_lead
        || (has_kana_or_cjk
            && decoded
                .chars()
                .any(|c| ('\u{3040}'..='\u{30FF}').contains(&c)))
}

/// Line ending mode for a `TextDocument`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum EndOfLine {
    #[default]
    Lf,
    Crlf,
}

impl EndOfLine {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
        }
    }

    /// Majority EOL detection: selects `Crlf` only when `\r\n` endings outnumber bare `\n` endings.
    pub fn detect(text: &str) -> Self {
        let mut crlf = 0usize;
        let mut lf_only = 0usize;
        let bytes = text.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                if i > 0 && bytes[i - 1] == b'\r' {
                    crlf += 1;
                } else {
                    lf_only += 1;
                }
            }
        }
        if crlf > lf_only {
            Self::Crlf
        } else {
            Self::Lf
        }
    }

    /// Zero-copy majority EOL detection directly over a `PieceTable`.
    pub fn detect_from_piece_table(buf: &PieceTable) -> Self {
        let (crlf, lf_only) = buf.detect_eol_counts();
        if crlf > lf_only {
            Self::Crlf
        } else {
            Self::Lf
        }
    }

    pub fn from_label(label: &str) -> Self {
        match label.trim().to_ascii_uppercase().as_str() {
            "CRLF" | "\r\n" => Self::Crlf,
            _ => Self::Lf,
        }
    }
}

/// A managed text document backed by a Piece Table, tracking dirty state,
/// version history, disk metadata, encoding/EOL metadata, and file conflict status.
pub struct TextDocument {
    pub buffer: Arc<RwLock<PieceTable>>,
    pub path: Option<PathBuf>,
    pub metadata: Option<FileMetadata>,
    pub is_dirty: bool,
    pub version_id: u64,
    pub saved_version_id: u64,
    /// Content-state version used to clear `is_dirty` when undoing/redoing back to the saved state.
    pub alternative_version_id: u64,
    /// `alternative_version_id` recorded at the last save/open/revert.
    pub saved_alternative_version_id: u64,
    next_alt_version_id: u64,
    pub language_id: String,
    pub encoding: TextEncoding,
    pub eol: EndOfLine,
    /// `eol` recorded at the last save/open/revert so EOL-only changes keep `is_dirty` accurate.
    pub saved_eol: EndOfLine,
    /// `true` when opened through the read-only binary/hex viewer fallback.
    pub is_binary: bool,
    /// `true` when mutations are disallowed (e.g. binary hex viewer fallback).
    pub is_read_only: bool,
    /// Raw bytes retained for binary hex viewer documents.
    pub raw_binary: Option<Arc<Vec<u8>>>,
    pub on_did_change_dirty: Emitter<bool>,
    pub on_did_save: Emitter<PathBuf>,
}

impl TextDocument {
    pub fn new(content: &str, path: Option<PathBuf>, language_id: Option<&str>) -> Self {
        let lang = language_id
            .map(|s| s.to_string())
            .or_else(|| {
                path.as_ref()
                    .map(|p| rustcode_base::map_path_to_lang_id(&p.to_string_lossy()).to_string())
            })
            .unwrap_or_else(|| "plaintext".to_string());

        let detected_eol = EndOfLine::detect(content);
        Self {
            buffer: Arc::new(RwLock::new(PieceTable::from_str(content))),
            path,
            metadata: None,
            is_dirty: false,
            version_id: 1,
            saved_version_id: 1,
            alternative_version_id: 0,
            saved_alternative_version_id: 0,
            next_alt_version_id: 1,
            language_id: lang,
            encoding: TextEncoding::Utf8,
            eol: detected_eol,
            saved_eol: detected_eol,
            is_binary: false,
            is_read_only: false,
            raw_binary: None,
            on_did_change_dirty: Emitter::new(),
            on_did_save: Emitter::new(),
        }
    }

    /// Construct a read-only binary/hex viewer document from raw bytes.
    pub fn from_binary_bytes(bytes: Vec<u8>, path: Option<PathBuf>) -> Self {
        let hex_view = format_hex_dump(&bytes, DEFAULT_BINARY_HEX_PREVIEW_BYTES);
        Self {
            buffer: Arc::new(RwLock::new(PieceTable::from_str(&hex_view))),
            path,
            metadata: None,
            is_dirty: false,
            version_id: 1,
            saved_version_id: 1,
            alternative_version_id: 0,
            saved_alternative_version_id: 0,
            next_alt_version_id: 1,
            language_id: "plaintext".to_string(),
            encoding: TextEncoding::Utf8,
            eol: EndOfLine::Lf,
            saved_eol: EndOfLine::Lf,
            is_binary: true,
            is_read_only: true,
            raw_binary: Some(Arc::new(bytes)),
            on_did_change_dirty: Emitter::new(),
            on_did_save: Emitter::new(),
        }
    }

    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    pub fn set_encoding(&mut self, encoding: TextEncoding) {
        self.encoding = encoding;
    }

    /// Update the document's file path and re-detect its canonical VS Code language ID
    /// from the filename/extension via [`rustcode_base::map_path_to_lang_id`].
    pub fn set_path(&mut self, path: Option<PathBuf>) {
        self.language_id = path
            .as_ref()
            .map(|p| rustcode_base::map_path_to_lang_id(&p.to_string_lossy()).to_string())
            .unwrap_or_else(|| "plaintext".to_string());
        self.path = path;
    }

    pub fn eol(&self) -> EndOfLine {
        self.eol
    }

    /// Update the document's line-ending mode AND convert all line endings in the underlying buffer.
    pub fn set_eol(&mut self, eol: EndOfLine) {
        if self.is_read_only || self.is_binary {
            return;
        }
        let converted = self.buffer.write().replace_all_eol(eol == EndOfLine::Crlf);
        let mode_changed = self.eol != eol;
        self.eol = eol;
        if converted || mode_changed {
            self.mark_edited();
        }
    }

    /// Open an existing file from disk synchronously with encoding auto-detection.
    pub fn open_sync<P: AsRef<Path>>(
        fs: &FileSystemService,
        path: P,
    ) -> Result<Self, FileSystemError> {
        Self::open_with_encoding_sync(fs, path, None)
    }

    /// Open an existing file from disk synchronously with an optional explicit encoding.
    pub fn open_with_encoding_sync<P: AsRef<Path>>(
        fs: &FileSystemService,
        path: P,
        encoding_hint: Option<TextEncoding>,
    ) -> Result<Self, FileSystemError> {
        Self::open_with_options_sync(fs, path, encoding_hint, true)
    }

    /// Open an existing file synchronously with explicit encoding hint and `files.autoGuessEncoding` toggle.
    pub fn open_with_options_sync<P: AsRef<Path>>(
        _fs: &FileSystemService,
        path: P,
        encoding_hint: Option<TextEncoding>,
        auto_guess_encoding: bool,
    ) -> Result<Self, FileSystemError> {
        let p = path.as_ref();
        if !rustcode_platform::workspace_fs::exists(p) {
            return Err(FileSystemError::NotFound(p.to_path_buf()));
        }
        let raw_bytes = rustcode_platform::workspace_fs::read(p)?;
        let (content, encoding) =
            TextEncoding::decode_with_options(&raw_bytes, encoding_hint, auto_guess_encoding)?;
        let meta = FileSystemService::compute_metadata(p, &content)?;

        let mut doc = Self::new(&content, Some(p.to_path_buf()), None);
        doc.encoding = encoding;
        doc.metadata = Some(meta);
        doc.is_dirty = false;
        doc.saved_version_id = doc.version_id;
        doc.saved_alternative_version_id = doc.alternative_version_id;
        Ok(doc)
    }

    /// Open a file synchronously, falling back to a read-only hex viewer buffer when binary content is detected.
    pub fn open_or_binary_sync<P: AsRef<Path>>(
        _fs: &FileSystemService,
        path: P,
        encoding_hint: Option<TextEncoding>,
        auto_guess_encoding: bool,
    ) -> Result<Self, FileSystemError> {
        let p = path.as_ref();
        if !rustcode_platform::workspace_fs::exists(p) {
            return Err(FileSystemError::NotFound(p.to_path_buf()));
        }
        let raw_bytes = rustcode_platform::workspace_fs::read(p)?;
        match TextEncoding::decode_with_options(&raw_bytes, encoding_hint, auto_guess_encoding) {
            Ok((content, encoding)) => {
                let meta = FileSystemService::compute_metadata(p, &content)?;
                let mut doc = Self::new(&content, Some(p.to_path_buf()), None);
                doc.encoding = encoding;
                doc.metadata = Some(meta);
                doc.is_dirty = false;
                doc.saved_version_id = doc.version_id;
                doc.saved_alternative_version_id = doc.alternative_version_id;
                Ok(doc)
            }
            Err(FileSystemError::Io(ref io_err))
                if io_err.kind() == std::io::ErrorKind::InvalidData =>
            {
                let mut doc = Self::from_binary_bytes(raw_bytes, Some(p.to_path_buf()));
                if let Ok(meta) = std::fs::metadata(p) {
                    doc.metadata = Some(FileMetadata {
                        path: p.to_path_buf(),
                        mtime: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                        size: meta.len(),
                        hash: 0,
                    });
                }
                Ok(doc)
            }
            Err(e) => Err(e),
        }
    }

    /// Open an existing file from disk asynchronously with encoding auto-detection.
    pub async fn open_async<P: AsRef<Path>>(path: P) -> Result<Self, FileSystemError> {
        Self::open_with_encoding_async(path, None).await
    }

    /// Open an existing file from disk asynchronously with an optional explicit encoding.
    pub async fn open_with_encoding_async<P: AsRef<Path>>(
        path: P,
        encoding_hint: Option<TextEncoding>,
    ) -> Result<Self, FileSystemError> {
        let fs = FileSystemService::new();
        Self::open_with_encoding_sync(&fs, path, encoding_hint)
    }

    pub fn text(&self) -> String {
        self.buffer.read().to_string()
    }

    /// Notify document that buffer content has changed with a fresh state ID.
    pub fn mark_edited(&mut self) {
        let state_id = self.next_alt_version_id;
        self.next_alt_version_id = self.next_alt_version_id.wrapping_add(1).max(1);
        self.mark_state_id(state_id);
    }

    /// Notify document that buffer content transitioned to a known undo/redo `state_id`.
    /// Increments monotonic `version_id` (for LSP `didChange`) and clears `is_dirty`
    /// automatically when `state_id` returns to `saved_alternative_version_id`.
    pub fn mark_state_id(&mut self, state_id: u64) {
        self.version_id = self.version_id.wrapping_add(1);
        self.alternative_version_id = state_id;
        if state_id >= self.next_alt_version_id {
            self.next_alt_version_id = state_id.wrapping_add(1).max(1);
        }
        let was_dirty = self.is_dirty;
        // A read-only document (the hex view of a binary file) never has unsaved changes
        // (hand-test note N9).
        self.is_dirty = !self.is_read_only
            && !self.is_binary
            && (self.alternative_version_id != self.saved_alternative_version_id
                || self.eol != self.saved_eol);

        if was_dirty != self.is_dirty {
            self.on_did_change_dirty.fire(self.is_dirty);
        }
    }

    /// Mark document as saved with fresh disk metadata.
    pub fn mark_saved(&mut self, metadata: FileMetadata) {
        self.metadata = Some(metadata.clone());
        self.saved_version_id = self.version_id;
        self.saved_alternative_version_id = self.alternative_version_id;
        self.saved_eol = self.eol;
        if self.is_dirty {
            self.is_dirty = false;
            self.on_did_change_dirty.fire(false);
        }
        self.on_did_save.fire(metadata.path);
    }

    /// Check if file on disk has diverged from our saved metadata.
    pub fn check_conflict(
        &self,
        fs: &FileSystemService,
    ) -> Result<Option<FileConflict>, FileSystemError> {
        if let (Some(path), Some(meta)) = (&self.path, &self.metadata) {
            fs.check_conflict(path, meta)
        } else {
            Ok(None)
        }
    }

    /// Save document to disk synchronously with atomic write in `self.encoding`.
    pub fn save_sync(&mut self, fs: &FileSystemService) -> Result<FileMetadata, FileSystemError> {
        self.save_with_encoding_sync(fs, self.encoding)
    }

    /// Save document to disk synchronously, converting to `encoding`.
    pub fn save_with_encoding_sync(
        &mut self,
        fs: &FileSystemService,
        encoding: TextEncoding,
    ) -> Result<FileMetadata, FileSystemError> {
        if self.is_read_only || self.is_binary {
            return Err(read_only_save_error());
        }
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "No file path set"))?
            .clone();
        let content = self.text();
        let meta = if encoding == TextEncoding::Utf8 {
            fs.write_atomic_sync(&path, &content)?
        } else {
            let bytes = encoding
                .try_encode(&content)
                .map_err(|e| e.into_save_error(&path))?;
            write_atomic_bytes_sync(fs, &path, &bytes, &content)?
        };
        self.encoding = encoding;
        self.mark_saved(meta.clone());
        Ok(meta)
    }

    /// Save document to disk asynchronously with atomic write in `self.encoding`.
    pub async fn save_async(
        &mut self,
        fs: &FileSystemService,
    ) -> Result<FileMetadata, FileSystemError> {
        if self.is_read_only || self.is_binary {
            return Err(read_only_save_error());
        }
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "No file path set"))?
            .clone();
        let content = self.text();
        let meta = if self.encoding == TextEncoding::Utf8 {
            fs.write_atomic(&path, &content).await?
        } else {
            let bytes = self
                .encoding
                .try_encode(&content)
                .map_err(|e| e.into_save_error(&path))?;
            write_atomic_bytes_async(fs, &path, &bytes, &content).await?
        };
        self.mark_saved(meta.clone());
        Ok(meta)
    }

    /// Revert document content to disk version synchronously.
    pub fn revert_sync(&mut self, _fs: &FileSystemService) -> Result<(), FileSystemError> {
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "No file path set"))?
            .clone();
        if !path.exists() {
            return Err(FileSystemError::NotFound(path));
        }
        let raw_bytes = std::fs::read(&path)?;
        let (content, encoding) = TextEncoding::decode(&raw_bytes, None)?;
        let meta = FileSystemService::compute_metadata(&path, &content)?;

        *self.buffer.write() = PieceTable::from_str(&content);
        self.encoding = encoding;
        self.eol = EndOfLine::detect(&content);
        self.saved_eol = self.eol;
        self.metadata = Some(meta);
        self.saved_version_id = self.version_id;
        self.saved_alternative_version_id = self.alternative_version_id;
        if self.is_dirty {
            self.is_dirty = false;
            self.on_did_change_dirty.fire(false);
        }
        Ok(())
    }
}

/// Encode `text` with `encoding`, writing `?` (through the encoder, so stateful encodings such
/// as ISO-2022-JP stay consistent) for each character it cannot store, and calling
/// `on_unmappable` for each one. Unlike `Encoding::encode`, this never emits HTML numeric
/// character references such as `&#26085;`.
fn encode_without_entities(
    encoding: &'static Encoding,
    text: &str,
    mut on_unmappable: impl FnMut(char),
) -> Vec<u8> {
    use encoding_rs::EncoderResult;
    let mut encoder = encoding.new_encoder();
    let mut out: Vec<u8> = Vec::with_capacity(text.len() + 16);
    let mut src = text;
    loop {
        let room = encoder
            .max_buffer_length_from_utf8_without_replacement(src.len())
            .unwrap_or(src.len().saturating_mul(4))
            .max(16);
        out.reserve(room);
        let (result, read) = encoder.encode_from_utf8_to_vec_without_replacement(src, &mut out, true);
        src = &src[read..];
        match result {
            EncoderResult::InputEmpty => break,
            EncoderResult::OutputFull => {}
            EncoderResult::Unmappable(c) => {
                on_unmappable(c);
                out.reserve(16);
                let _ = encoder.encode_from_utf8_to_vec_without_replacement("?", &mut out, false);
            }
        }
    }
    out
}

/// Characters a document holds that its encoding cannot store, found before saving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnencodableText {
    /// The encoding that cannot store them.
    pub encoding: TextEncoding,
    /// The first such character in the document.
    pub first: char,
    /// How many such characters the document holds.
    pub count: usize,
    /// The file the save was for, when known.
    pub path: Option<PathBuf>,
}

impl std::fmt::Display for UnencodableText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The file contains characters that cannot be saved in {} (for example '{}').",
            self.encoding.label(),
            self.first
        )
    }
}

impl std::error::Error for UnencodableText {}

impl UnencodableText {
    /// Wrap as the error a save of `path` returns, so nothing reaches the disk.
    pub fn into_save_error(mut self, path: &Path) -> FileSystemError {
        self.path = Some(path.to_path_buf());
        FileSystemError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, self))
    }

    /// The characters a failed save could not store, when that is why it failed.
    pub fn from_save_error(err: &FileSystemError) -> Option<&UnencodableText> {
        match err {
            FileSystemError::Io(io) => io.get_ref()?.downcast_ref::<UnencodableText>(),
            _ => None,
        }
    }
}

pub(crate) fn read_only_save_error() -> FileSystemError {
    FileSystemError::Io(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "Cannot save read-only or binary hex viewer document",
    ))
}

pub(crate) fn write_atomic_bytes_sync(
    fs: &FileSystemService,
    target: &Path,
    bytes: &[u8],
    decoded_content: &str,
) -> Result<FileMetadata, FileSystemError> {
    use std::io::Write;
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if parent != Path::new(".") {
        std::fs::create_dir_all(parent)?;
    }
    let file_stem = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document");
    let temp_path = parent.join(format!(".{}.tmp.{}", file_stem, uuid::Uuid::new_v4().simple()));
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&temp_path);
        return Err(FileSystemError::Io(e));
    }
    if let Err(e) = std::fs::rename(&temp_path, target) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(FileSystemError::Io(e));
    }
    let meta = std::fs::metadata(target)?;
    let metadata = FileMetadata {
        path: target.to_path_buf(),
        mtime: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        size: meta.len(),
        hash: hash_content(decoded_content),
    };
    fs.on_did_change.fire(FileChangeEvent {
        path: target.to_path_buf(),
        change_type: FileChangeType::Changed,
    });
    Ok(metadata)
}

pub(crate) async fn write_atomic_bytes_async(
    fs: &FileSystemService,
    target: &Path,
    bytes: &[u8],
    decoded_content: &str,
) -> Result<FileMetadata, FileSystemError> {
    write_atomic_bytes_sync(fs, target, bytes, decoded_content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_document_dirty_tracking_and_atomic_save() {
        let tmp_dir = std::env::temp_dir().join(format!("rustcode_doc_test_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let path = tmp_dir.join("test_doc.rs");

        let fs = FileSystemService::new();
        let mut doc = TextDocument::new("fn original() {}", Some(path.clone()), Some("rust"));
        assert!(!doc.is_dirty);

        // Edit
        doc.buffer.write().insert(16, "\n// added");
        doc.mark_edited();
        assert!(doc.is_dirty);

        // Save
        let meta = doc.save_sync(&fs).unwrap();
        assert!(!doc.is_dirty);
        assert_eq!(meta.path, path);
        assert_eq!(doc.text(), "fn original() {}\n// added");

        // External conflict test
        std::fs::write(&path, "external change").unwrap();
        let conflict = doc.check_conflict(&fs).unwrap();
        assert!(matches!(conflict, Some(FileConflict::ModifiedOnDisk { .. })));

        // Revert
        doc.revert_sync(&fs).unwrap();
        assert_eq!(doc.text(), "external change");
        assert!(!doc.is_dirty);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_document_map_ext_to_lang_id_all_14_languages() {
        for (filename, expected) in [
            ("main.rs", "rust"),
            ("app.js", "javascript"),
            ("app.jsx", "javascriptreact"),
            ("app.mjs", "javascript"),
            ("app.cjs", "javascript"),
            ("app.ts", "typescript"),
            ("app.tsx", "typescriptreact"),
            ("app.mts", "typescript"),
            ("app.cts", "typescript"),
            ("script.py", "python"),
            ("script.pyw", "python"),
            ("stubs.pyi", "python"),
            ("data.json", "json"),
            ("settings.jsonc", "jsonc"),
            ("README.md", "markdown"),
            ("notes.markdown", "markdown"),
            ("server.go", "go"),
            ("driver.c", "c"),
            ("driver.h", "c"),
            ("widget.cpp", "cpp"),
            ("widget.cc", "cpp"),
            ("widget.cxx", "cpp"),
            ("widget.hpp", "cpp"),
            ("widget.hh", "cpp"),
            ("widget.hxx", "cpp"),
            ("page.html", "html"),
            ("page.htm", "html"),
            ("style.css", "css"),
            ("theme.scss", "scss"),
            ("base.less", "less"),
            ("Cargo.toml", "toml"),
            ("deploy.yaml", "yaml"),
            ("deploy.yml", "yaml"),
            ("notes.txt", "plaintext"),
            ("notes.text", "plaintext"),
            ("output.log", "plaintext"),
            ("run.sh", "shellscript"),
            ("init.bash", "shellscript"),
            ("MAIN.RS", "rust"),
            ("NOTES.TXT", "plaintext"),
            ("WIDGET.CPP", "cpp"),
            ("archive.xyz", "plaintext"),
            ("Makefile", "makefile"),
            ("Dockerfile", "dockerfile"),
            ("CMakeLists.txt", "cmake"),
            (".gitignore", "ignore"),
            (".env", "properties"),
            ("Cargo.lock", "toml"),
            ("Jenkinsfile", "groovy"),
        ] {
            let doc = TextDocument::new("", Some(PathBuf::from(filename)), None);
            assert_eq!(doc.language_id, expected, "mismatch for {filename}");
        }
        assert_eq!(TextDocument::new("", None, None).language_id, "plaintext");
    }

    #[test]
    fn test_document_filename_detection_open_sync_async_and_set_path() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode_doc_lang_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let fs = FileSystemService::new();

        let dockerfile = tmp_dir.join("Dockerfile");
        std::fs::write(&dockerfile, "FROM rust:1.80\n").unwrap();
        let doc_sync = TextDocument::open_sync(&fs, &dockerfile).unwrap();
        assert_eq!(doc_sync.language_id, "dockerfile");

        let cmake = tmp_dir.join("CMakeLists.txt");
        std::fs::write(&cmake, "cmake_minimum_required(VERSION 3.20)\n").unwrap();
        let doc_async = {
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let mut fut = std::pin::pin!(TextDocument::open_async(&cmake));
            match std::future::Future::poll(fut.as_mut(), &mut cx) {
                std::task::Poll::Ready(res) => res.unwrap(),
                std::task::Poll::Pending => panic!("open_async should resolve immediately"),
            }
        };
        assert_eq!(doc_async.language_id, "cmake");

        let mut doc = TextDocument::new("body {}", None, None);
        assert_eq!(doc.language_id, "plaintext");
        doc.set_path(Some(PathBuf::from("src/App.tsx")));
        assert_eq!(doc.language_id, "typescriptreact");
        doc.set_path(Some(PathBuf::from("Cargo.lock")));
        assert_eq!(doc.language_id, "toml");
        doc.set_path(Some(PathBuf::from(".gitignore")));
        assert_eq!(doc.language_id, "ignore");
        doc.set_path(Some(PathBuf::from(".env")));
        assert_eq!(doc.language_id, "properties");
        doc.set_path(Some(PathBuf::from("Jenkinsfile")));
        assert_eq!(doc.language_id, "groovy");
        doc.set_path(None);
        assert_eq!(doc.language_id, "plaintext");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_document_encodings_and_binary_rejection_m3_11() {
        let tmp_dir = std::env::temp_dir()
            .join(format!("rustcode_enc_test_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let fs = FileSystemService::new();

        // 1. UTF-8 with BOM round-trip
        let p_utf8_bom = tmp_dir.join("bom.txt");
        std::fs::write(&p_utf8_bom, b"\xEF\xBB\xBFhello BOM").unwrap();
        let mut doc_bom = TextDocument::open_sync(&fs, &p_utf8_bom).unwrap();
        assert_eq!(doc_bom.encoding, TextEncoding::Utf8Bom);
        assert_eq!(doc_bom.text(), "hello BOM");
        doc_bom.save_sync(&fs).unwrap();
        assert_eq!(std::fs::read(&p_utf8_bom).unwrap(), b"\xEF\xBB\xBFhello BOM");

        // 2. UTF-16LE BOM round-trip
        let p_u16le = tmp_dir.join("u16le.txt");
        let mut le_bytes = vec![0xFF, 0xFE];
        for cu in "hi🦀".encode_utf16() {
            le_bytes.extend_from_slice(&cu.to_le_bytes());
        }
        std::fs::write(&p_u16le, &le_bytes).unwrap();
        let mut doc_le = TextDocument::open_sync(&fs, &p_u16le).unwrap();
        assert_eq!(doc_le.encoding, TextEncoding::Utf16Le);
        assert_eq!(doc_le.text(), "hi🦀");
        doc_le.save_sync(&fs).unwrap();
        assert_eq!(std::fs::read(&p_u16le).unwrap(), le_bytes);

        // 3. UTF-16BE BOM round-trip
        let p_u16be = tmp_dir.join("u16be.txt");
        let mut be_bytes = vec![0xFE, 0xFF];
        for cu in "BE café".encode_utf16() {
            be_bytes.extend_from_slice(&cu.to_be_bytes());
        }
        std::fs::write(&p_u16be, &be_bytes).unwrap();
        let doc_be = TextDocument::open_sync(&fs, &p_u16be).unwrap();
        assert_eq!(doc_be.encoding, TextEncoding::Utf16Be);
        assert_eq!(doc_be.text(), "BE café");

        // 4. Windows-1252 single-byte 0xE9 -> 'é'
        let p_win1252 = tmp_dir.join("win1252.txt");
        std::fs::write(&p_win1252, b"caf\xE9").unwrap();
        let mut doc_1252 = TextDocument::open_sync(&fs, &p_win1252).unwrap();
        assert_eq!(doc_1252.encoding, TextEncoding::Windows1252);
        assert_eq!(doc_1252.text(), "café");
        doc_1252.save_sync(&fs).unwrap();
        assert_eq!(std::fs::read(&p_win1252).unwrap(), b"caf\xE9");

        // 5. Shift-JIS explicit decode + save round-trip
        let p_sjis = tmp_dir.join("sjis.txt");
        let sjis_bytes = TextEncoding::ShiftJis.encode("日本語");
        std::fs::write(&p_sjis, &sjis_bytes).unwrap();
        let mut doc_sjis =
            TextDocument::open_with_encoding_sync(&fs, &p_sjis, Some(TextEncoding::ShiftJis))
                .unwrap();
        assert_eq!(doc_sjis.encoding, TextEncoding::ShiftJis);
        assert_eq!(doc_sjis.text(), "日本語");
        doc_sjis.save_sync(&fs).unwrap();
        assert_eq!(std::fs::read(&p_sjis).unwrap(), sjis_bytes);

        // 6. Binary file with NUL bytes without UTF-16 BOM rejected cleanly
        let p_bin = tmp_dir.join("blob.bin");
        std::fs::write(&p_bin, b"\x7FELF\x00\x01\x02\x00binary").unwrap();
        let err = TextDocument::open_sync(&fs, &p_bin).err().unwrap();
        assert!(matches!(
            err,
            FileSystemError::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::InvalidData
        ));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_document_40_plus_encodings_and_roundtrips() {
        let all = TextEncoding::all();
        assert!(
            all.len() >= 40,
            "expected at least 40 encodings, got {}",
            all.len()
        );
        let mut ids = std::collections::HashSet::new();
        for &enc in all {
            assert!(!enc.id().is_empty());
            assert!(!enc.label().is_empty());
            assert!(ids.insert(enc.id()), "duplicate encoding id {}", enc.id());
            assert_eq!(TextEncoding::from_label(enc.id()), Some(enc));
            assert_eq!(TextEncoding::from_label(enc.label()), Some(enc));
        }

        // Round-trip representative encodings across Unicode, CJK, Cyrillic, Hebrew, Arabic, Greek, Western, Central European
        let samples: &[(TextEncoding, &str)] = &[
            (TextEncoding::Utf8, "hello café 🦀"),
            (TextEncoding::Utf8Bom, "hello café 🦀"),
            (TextEncoding::Utf16Le, "UTF-16 LE café 🚀"),
            (TextEncoding::Utf16Be, "UTF-16 BE café 🚀"),
            (TextEncoding::Utf16LeNoBom, "NoBOM LE café"),
            (TextEncoding::Utf16BeNoBom, "NoBOM BE café"),
            (TextEncoding::ShiftJis, "日本語のテスト"),
            (TextEncoding::EucJp, "日本語のテスト"),
            (TextEncoding::Iso2022Jp, "日本語のテスト"),
            (TextEncoding::EucKr, "안녕하세요 테스트"),
            (TextEncoding::Gb18030, "中文编码测试"),
            (TextEncoding::Gbk, "中文编码测试"),
            (TextEncoding::Big5, "繁體中文測試"),
            (TextEncoding::Windows1250, "zażółć gęślą jaźń"),
            (TextEncoding::Windows1251, "Привет мир"),
            (TextEncoding::Windows1252, "café résumé naïve"),
            (TextEncoding::Windows1253, "Καλημέρα κόσμε"),
            (TextEncoding::Windows1254, "İstanbul Türkçe"),
            (TextEncoding::Windows1255, "שלום עולם"),
            (TextEncoding::Windows1256, "مرحبا بالعالم"),
            (TextEncoding::Windows1257, "Lietuvių kalba"),
            (TextEncoding::Windows1258, "Xin chào"),
            (TextEncoding::Koi8R, "Привет мир"),
            (TextEncoding::Koi8U, "Привіт світ"),
            (TextEncoding::Ibm866, "Привет мир"),
            (TextEncoding::Iso8859_2, "zażółć gęślą jaźń"),
            (TextEncoding::Iso8859_5, "Привет мир"),
            (TextEncoding::Iso8859_7, "Καλημέρα κόσμε"),
            (TextEncoding::Iso8859_8, "שלום עולם"),
            (TextEncoding::Iso8859_15, "café €"),
            (TextEncoding::Windows874, "สวัสดีครับ"),
            (TextEncoding::Macintosh, "café résumé"),
        ];
        for &(enc, sample) in samples {
            let encoded = enc.encode(sample);
            let (decoded, used_enc) = TextEncoding::decode(&encoded, Some(enc)).unwrap();
            assert_eq!(used_enc, enc, "encoding mismatch for {:?}", enc);
            assert_eq!(decoded, sample, "round-trip failed for {:?}", enc);
        }
    }

    #[test]
    fn test_non_utf8_bytes_round_trip_without_auto_guess() {
        // Hand-test bug C1: a Latin-1 CRLF file must not open empty or lose bytes on save.
        let latin1: Vec<u8> = b"caf\xe9 na\xefve\r\n\xa9 2026\r\n".to_vec();
        let (text, enc) = TextEncoding::decode_with_options(&latin1, None, false).unwrap();
        assert!(!text.is_empty());
        assert!(text.contains("caf\u{e9}"));
        assert_eq!(enc.encode(&text), latin1);

        let every_byte: Vec<u8> = (1u8..=255).collect();
        let (text, enc) = TextEncoding::decode_with_options(&every_byte, None, false).unwrap();
        assert_eq!(enc.encode(&text), every_byte);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("latin1-crlf.txt");
        std::fs::write(&path, &latin1).unwrap();
        let fs = FileSystemService::new();
        let mut doc = TextDocument::open_or_binary_sync(&fs, &path, None, false).unwrap();
        assert!(!doc.is_binary);
        let len = doc.buffer.read().len();
        doc.buffer.write().insert(len, "a");
        doc.mark_edited();
        doc.save_sync(&fs).unwrap();
        let mut expected = latin1.clone();
        expected.push(b'a');
        assert_eq!(std::fs::read(&path).unwrap(), expected);
    }

    #[test]
    fn test_document_bomless_utf16_and_auto_guess_encoding() {
        // 1. BOM-less UTF-16 LE & BE detection
        let src = "fn main() {\n    println!(\"hello world\");\n}\n";
        let le_no_bom = TextEncoding::Utf16LeNoBom.encode(src);
        let (dec_le, enc_le) = TextEncoding::decode_with_options(&le_no_bom, None, false).unwrap();
        assert_eq!(enc_le, TextEncoding::Utf16LeNoBom);
        assert_eq!(dec_le, src);

        let be_no_bom = TextEncoding::Utf16BeNoBom.encode(src);
        let (dec_be, enc_be) = TextEncoding::decode_with_options(&be_no_bom, None, false).unwrap();
        assert_eq!(enc_be, TextEncoding::Utf16BeNoBom);
        assert_eq!(dec_be, src);

        // 2. ISO-2022-JP, Shift-JIS, EUC-JP, Windows-1251, KOI8-R auto-guess
        let jp = "日本語のテキストファイルです。コードのエンコーディング自動判別テスト。";
        let iso_bytes = TextEncoding::Iso2022Jp.encode(jp);
        let (dec_iso, enc_iso) = TextEncoding::decode_with_options(&iso_bytes, None, true).unwrap();
        assert_eq!(enc_iso, TextEncoding::Iso2022Jp);
        assert_eq!(dec_iso, jp);

        let sjis_bytes = TextEncoding::ShiftJis.encode(jp);
        let (dec_sjis, enc_sjis) =
            TextEncoding::decode_with_options(&sjis_bytes, None, true).unwrap();
        assert_eq!(enc_sjis, TextEncoding::ShiftJis);
        assert_eq!(dec_sjis, jp);

        let eucjp_bytes = TextEncoding::EucJp.encode(jp);
        let (dec_eucjp, enc_eucjp) =
            TextEncoding::decode_with_options(&eucjp_bytes, None, true).unwrap();
        assert_eq!(enc_eucjp, TextEncoding::EucJp);
        assert_eq!(dec_eucjp, jp);

        let ru = "Привет мир! Это тест автоматического определения кодировки текста на русском языке.";
        let w1251_bytes = TextEncoding::Windows1251.encode(ru);
        let (dec_1251, enc_1251) =
            TextEncoding::decode_with_options(&w1251_bytes, None, true).unwrap();
        assert_eq!(enc_1251, TextEncoding::Windows1251);
        assert_eq!(dec_1251, ru);

        let koi8r_bytes = TextEncoding::Koi8R.encode(ru);
        let (dec_koi, enc_koi) =
            TextEncoding::decode_with_options(&koi8r_bytes, None, true).unwrap();
        assert_eq!(enc_koi, TextEncoding::Koi8R);
        assert_eq!(dec_koi, ru);

        // When auto_guess == false, non-UTF8 bytes fall back to lossless Windows-1252.
        let (dec_no_guess, enc_no_guess) =
            TextEncoding::decode_with_options(&w1251_bytes, None, false).unwrap();
        assert_eq!(enc_no_guess, TextEncoding::Windows1252);
        assert_eq!(TextEncoding::Windows1252.encode(&dec_no_guess), w1251_bytes);
    }

    #[test]
    fn test_auto_guess_shift_jis_vs_euc_kr_and_cjk_disambiguation() {
        // Short Shift-JIS katakana/hiragana/kanji/halfwidth katakana MUST NOT be misclassified as EUC-KR
        // (CP949/UHC extended Hangul overlaps Shift-JIS 0x81..=0x9F lead bytes with ASCII trails).
        for sample in ["テスト", "こんにちは", "日本語", "東京", "ﾃｽﾄ"] {
            let bytes = TextEncoding::ShiftJis.encode(sample);
            let (decoded, enc) = TextEncoding::decode_with_options(&bytes, None, true).unwrap();
            assert_eq!(
                enc,
                TextEncoding::ShiftJis,
                "expected ShiftJis for {sample:?}, bytes={bytes:02X?}"
            );
            assert_eq!(decoded, sample);
        }

        // Genuine EUC-KR Korean text must still be detected as EucKr
        for sample in ["안녕하세요 테스트", "한글", "대한민국"] {
            let bytes = TextEncoding::EucKr.encode(sample);
            let (decoded, enc) = TextEncoding::decode_with_options(&bytes, None, true).unwrap();
            assert_eq!(
                enc,
                TextEncoding::EucKr,
                "expected EucKr for {sample:?}, bytes={bytes:02X?}"
            );
            assert_eq!(decoded, sample);
        }

        // GB18030, Big5, EUC-JP, Windows-1252, and UTF-8 must remain accurate
        let gb_text = "中文编码测试";
        let (dec_gb, enc_gb) =
            TextEncoding::decode_with_options(&TextEncoding::Gb18030.encode(gb_text), None, true)
                .unwrap();
        assert_eq!(enc_gb, TextEncoding::Gb18030);
        assert_eq!(dec_gb, gb_text);

        let big5_text = "繁體中文測試";
        let (dec_big5, enc_big5) =
            TextEncoding::decode_with_options(&TextEncoding::Big5.encode(big5_text), None, true)
                .unwrap();
        assert_eq!(enc_big5, TextEncoding::Big5);
        assert_eq!(dec_big5, big5_text);

        let eucjp_text = "日本語のテスト";
        let (dec_ejp, enc_ejp) =
            TextEncoding::decode_with_options(&TextEncoding::EucJp.encode(eucjp_text), None, true)
                .unwrap();
        assert_eq!(enc_ejp, TextEncoding::EucJp);
        assert_eq!(dec_ejp, eucjp_text);

        let utf8_text = "テスト 안녕하세요 中文";
        let (dec_u8, enc_u8) =
            TextEncoding::decode_with_options(utf8_text.as_bytes(), None, true).unwrap();
        assert_eq!(enc_u8, TextEncoding::Utf8);
        assert_eq!(dec_u8, utf8_text);
    }

    #[test]
    fn test_document_majority_eol_buffer_converting_set_eol_and_binary_hex_viewer() {
        // Majority EOL detection
        assert_eq!(EndOfLine::detect("a\r\nb\r\nc\nd"), EndOfLine::Crlf);
        assert_eq!(EndOfLine::detect("a\r\nb\nc\nd"), EndOfLine::Lf);
        assert_eq!(EndOfLine::detect("a\r\nb\nc"), EndOfLine::Lf); // tie defaults to LF

        // Buffer-converting set_eol
        let mut doc = TextDocument::new("one\ntwo\nthree", None, Some("plaintext"));
        assert_eq!(doc.eol, EndOfLine::Lf);
        assert!(!doc.is_dirty);
        doc.set_eol(EndOfLine::Crlf);
        assert_eq!(doc.eol, EndOfLine::Crlf);
        assert_eq!(doc.text(), "one\r\ntwo\r\nthree");
        assert!(doc.is_dirty);
        doc.set_eol(EndOfLine::Lf);
        assert_eq!(doc.eol, EndOfLine::Lf);
        assert_eq!(doc.text(), "one\ntwo\nthree");

        // Binary / hex viewer fallback
        let tmp_dir =
            std::env::temp_dir().join(format!("rustcode_bin_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let p_bin = tmp_dir.join("sample.bin");
        let raw = b"\x7FELF\x00\x01\x02\x00HelloBin!\xFF\x00".to_vec();
        std::fs::write(&p_bin, &raw).unwrap();

        let fs = FileSystemService::new();
        let bin_doc = TextDocument::open_or_binary_sync(&fs, &p_bin, None, false).unwrap();
        assert!(bin_doc.is_binary);
        assert!(bin_doc.is_read_only);
        assert_eq!(bin_doc.raw_binary.as_deref(), Some(&raw));
        let dump = bin_doc.text();
        assert!(dump.contains("00000000  "));
        assert!(dump.contains("7f 45 4c 46"));
        assert!(dump.contains("HelloBin"));

        // Saving a binary / read-only document MUST fail with PermissionDenied and preserve disk bytes
        let mut bin_doc = bin_doc;
        let err_sync = bin_doc.save_sync(&fs).unwrap_err();
        assert!(matches!(
            err_sync,
            FileSystemError::Io(ref e) if e.kind() == std::io::ErrorKind::PermissionDenied
        ));
        let err_enc = bin_doc
            .save_with_encoding_sync(&fs, TextEncoding::Utf8)
            .unwrap_err();
        assert!(matches!(
            err_enc,
            FileSystemError::Io(ref e) if e.kind() == std::io::ErrorKind::PermissionDenied
        ));
        {
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let mut fut = std::pin::pin!(bin_doc.save_async(&fs));
            match std::future::Future::poll(fut.as_mut(), &mut cx) {
                std::task::Poll::Ready(Err(FileSystemError::Io(ref e))) => {
                    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
                }
                other => panic!("expected PermissionDenied from save_async, got {:?}", other),
            }
        }
        assert_eq!(std::fs::read(&p_bin).unwrap(), raw);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn encoding_never_writes_html_entities_for_unstorable_characters() {
        for enc in [
            TextEncoding::Windows1252,
            TextEncoding::Iso8859_1,
            TextEncoding::Ascii,
            TextEncoding::Windows1251,
            TextEncoding::ShiftJis,
            TextEncoding::Iso2022Jp,
            TextEncoding::Big5,
        ] {
            let bytes = enc.encode("ab 日本 \u{1F980} cd");
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains("&#"), "{enc:?} wrote an HTML entity: {text}");
        }
        let err = TextEncoding::Windows1252.try_encode("café 日本").unwrap_err();
        assert_eq!(err.first, '日');
        assert_eq!(err.count, 2);
        assert_eq!(err.encoding, TextEncoding::Windows1252);
        assert!(TextEncoding::Windows1252.try_encode("café €").is_ok());
        assert_eq!(TextEncoding::Ascii.try_encode("aé").unwrap_err().first, 'é');
        assert_eq!(TextEncoding::Iso8859_1.try_encode("é€").unwrap_err().first, '€');
        assert!(TextEncoding::Utf16Le.can_encode("日本 \u{1F980}"));
        assert!(TextEncoding::ShiftJis.can_encode("日本語"));
        // A stateful encoder stays decodable around the stand-in character.
        let jis = TextEncoding::Iso2022Jp.encode("日\u{1F980}本");
        let (decoded, _) =
            TextEncoding::decode_with_options(&jis, Some(TextEncoding::Iso2022Jp), false).unwrap();
        assert_eq!(decoded, "日?本");
    }

    #[test]
    fn saving_characters_the_encoding_cannot_store_fails_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let fs = FileSystemService::new();
        let path = dir.path().join("latin1-crlf.txt");
        std::fs::write(&path, b"caf\xE9\r\n").unwrap();
        let mut doc = TextDocument::open_sync(&fs, &path).unwrap();
        assert_eq!(doc.encoding, TextEncoding::Windows1252);
        doc.buffer.write().insert(0, "日本");
        doc.mark_edited();

        let err = doc.save_sync(&fs).unwrap_err();
        let unencodable = UnencodableText::from_save_error(&err).expect("unencodable error");
        assert_eq!(unencodable.first, '日');
        assert_eq!(unencodable.path.as_deref(), Some(path.as_path()));
        assert_eq!(std::fs::read(&path).unwrap(), b"caf\xE9\r\n");
        assert!(doc.is_dirty);
        assert_eq!(doc.encoding, TextEncoding::Windows1252);

        // Explicitly saving with another single-byte encoding is refused the same way.
        assert!(doc
            .save_with_encoding_sync(&fs, TextEncoding::Iso8859_1)
            .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"caf\xE9\r\n");

        // Saving as UTF-8 keeps every character.
        doc.save_with_encoding_sync(&fs, TextEncoding::Utf8).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "日本café\r\n");
        assert!(!doc.is_dirty);
        assert_eq!(doc.encoding, TextEncoding::Utf8);

        // Auto-save goes through the same check.
        let path2 = dir.path().join("auto.txt");
        std::fs::write(&path2, b"caf\xE9").unwrap();
        let doc2 = Arc::new(RwLock::new(TextDocument::open_sync(&fs, &path2).unwrap()));
        doc2.write().buffer.write().insert(0, "日");
        doc2.write().mark_edited();
        let mut auto = AutoSaveService::new(AutoSaveConfig {
            mode: AutoSaveMode::OnWindowChange,
            ..Default::default()
        });
        auto.register(doc2.clone());
        let results = auto.on_window_blur(&fs);
        assert_eq!(results.len(), 1);
        assert!(results[0]
            .as_ref()
            .is_err_and(|e| UnencodableText::from_save_error(e).is_some()));
        assert_eq!(std::fs::read(&path2).unwrap(), b"caf\xE9");
    }
}
