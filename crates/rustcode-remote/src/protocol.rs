//! Wire protocol for the RustCode remote tunnel.
//!
//! Every message is a MessagePack-encoded [`Frame`] wrapped in the shared
//! `Content-Length` framing from [`rustcode_protocols::codec`]. A single tunnel
//! multiplexes request/response RPC (filesystem, exec, server control),
//! fire-and-forget notifications (process exit, file watcher events, PTY resize),
//! and any number of bidirectional byte channels (process stdio, PTY streams,
//! remote extension host / LSP / DAP pipes).

use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::fmt;

/// Tunnel protocol version negotiated in `server.hello`.
pub const PROTOCOL_VERSION: u32 = 1;
/// Version of this crate's server/client implementation.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Maximum payload carried by a single `Data` frame; larger writes are chunked.
pub const MAX_DATA_CHUNK: usize = 64 * 1024;

/// Opaque byte buffer serialized as MessagePack `bin` (and as an array of numbers in JSON).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ByteBuf(pub Vec<u8>);

impl fmt::Debug for ByteBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ByteBuf({} bytes)", self.0.len())
    }
}

impl From<Vec<u8>> for ByteBuf {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

impl Serialize for ByteBuf {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for ByteBuf {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ByteBufVisitor;
        impl<'de> Visitor<'de> for ByteBufVisitor {
            type Value = ByteBuf;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a byte buffer")
            }
            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<ByteBuf, E> {
                Ok(ByteBuf(v.to_vec()))
            }
            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<ByteBuf, E> {
                Ok(ByteBuf(v))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<ByteBuf, E> {
                Ok(ByteBuf(v.as_bytes().to_vec()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ByteBuf, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(b) = seq.next_element::<u8>()? {
                    out.push(b);
                }
                Ok(ByteBuf(out))
            }
        }
        deserializer.deserialize_byte_buf(ByteBufVisitor)
    }
}

/// Structured error carried in responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct RemoteError {
    pub code: String,
    pub message: String,
}

impl RemoteError {
    pub const NOT_FOUND: &'static str = "FileNotFound";
    pub const EXISTS: &'static str = "FileExists";
    pub const IS_DIRECTORY: &'static str = "FileIsADirectory";
    pub const NOT_DIRECTORY: &'static str = "FileNotADirectory";
    pub const NO_PERMISSIONS: &'static str = "NoPermissions";
    pub const UNAUTHORIZED: &'static str = "Unauthorized";
    pub const METHOD_NOT_FOUND: &'static str = "MethodNotFound";
    pub const INVALID_PARAMS: &'static str = "InvalidParams";
    pub const UNAVAILABLE: &'static str = "Unavailable";
    pub const CONNECTION_CLOSED: &'static str = "ConnectionClosed";
    pub const TIMEOUT: &'static str = "Timeout";
    pub const PROTOCOL: &'static str = "ProtocolError";
    pub const INTERNAL: &'static str = "Internal";

    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(Self::INVALID_PARAMS, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(Self::INTERNAL, message)
    }

    pub fn connection_closed() -> Self {
        Self::new(Self::CONNECTION_CLOSED, "remote tunnel connection closed")
    }

    /// Map an `std::io::Error` into a VS Code `FileSystemError`-style code.
    pub fn from_io(err: &std::io::Error, context: &str) -> Self {
        use std::io::ErrorKind;
        let code = match err.kind() {
            ErrorKind::NotFound => Self::NOT_FOUND,
            ErrorKind::AlreadyExists => Self::EXISTS,
            ErrorKind::PermissionDenied => Self::NO_PERMISSIONS,
            ErrorKind::IsADirectory => Self::IS_DIRECTORY,
            ErrorKind::NotADirectory => Self::NOT_DIRECTORY,
            ErrorKind::DirectoryNotEmpty => Self::NO_PERMISSIONS,
            _ => Self::INTERNAL,
        };
        Self::new(code, format!("{context}: {err}"))
    }

    pub fn is_not_found(&self) -> bool {
        self.code == Self::NOT_FOUND
    }
}

/// A single tunnel frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum Frame {
    /// RPC request; `bytes` carries binary payloads such as file contents.
    Request {
        id: u64,
        method: String,
        #[serde(default)]
        params: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes: Option<ByteBuf>,
    },
    /// RPC response; exactly one of `result`/`error` is meaningful.
    Response {
        id: u64,
        #[serde(default)]
        result: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<RemoteError>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes: Option<ByteBuf>,
    },
    /// Fire-and-forget notification.
    Notify {
        method: String,
        #[serde(default)]
        params: Value,
    },
    /// Bytes on a multiplexed channel.
    Data { ch: u32, data: ByteBuf },
    /// Half-close: the sender will not write more bytes to this channel.
    Eof { ch: u32 },
    /// Full close: the channel is gone.
    Close { ch: u32 },
}

impl Frame {
    pub fn encode(&self) -> Result<Vec<u8>, RemoteError> {
        rmp_serde::to_vec_named(self)
            .map_err(|e| RemoteError::new(RemoteError::PROTOCOL, format!("encode frame: {e}")))
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, RemoteError> {
        rmp_serde::from_slice(bytes)
            .map_err(|e| RemoteError::new(RemoteError::PROTOCOL, format!("decode frame: {e}")))
    }
}

/// Information returned by the server during the `server.hello` handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    pub protocol_version: u32,
    pub server_version: String,
    pub os: String,
    pub arch: String,
    pub hostname: String,
    pub home_dir: Option<String>,
    pub cwd: String,
    pub path_separator: String,
    pub default_shell: String,
    pub node_binary: Option<String>,
    pub ext_host_entry: Option<String>,
}

/// File type reported by `fs.stat` / `fs.readDir` (mirrors `vscode.FileType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteFileType {
    Unknown,
    File,
    Directory,
    SymbolicLink,
}

impl RemoteFileType {
    pub fn from_metadata(meta: &std::fs::Metadata) -> Self {
        if meta.is_dir() {
            Self::Directory
        } else if meta.is_file() {
            Self::File
        } else if meta.file_type().is_symlink() {
            Self::SymbolicLink
        } else {
            Self::Unknown
        }
    }

    /// Numeric value used by `vscode.FileType`.
    pub fn vscode_value(self) -> u32 {
        match self {
            Self::Unknown => 0,
            Self::File => 1,
            Self::Directory => 2,
            Self::SymbolicLink => 64,
        }
    }
}

/// Result of `fs.stat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFileStat {
    #[serde(rename = "type")]
    pub file_type: RemoteFileType,
    pub is_symlink: bool,
    pub size: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub readonly: bool,
}

/// One entry of `fs.readDir`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDirEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub file_type: RemoteFileType,
}

/// File watcher change kinds sent in `fs.didChange` notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteFileChangeType {
    Created,
    Changed,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFileChange {
    #[serde(rename = "type")]
    pub change_type: RemoteFileChangeType,
    pub path: String,
}

/// Result of `process.exec`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Metadata for an extension installed on the remote `rustcode-server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteExtensionInfo {
    pub id: String,
    pub publisher: String,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub extension_kind: Vec<String>,
    pub install_path: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frames_roundtrip_through_msgpack() {
        let frames = vec![
            Frame::Request {
                id: 7,
                method: "fs.writeFile".into(),
                params: json!({"path": "/tmp/a.txt", "create": true}),
                bytes: Some(ByteBuf(vec![0, 1, 2, 255])),
            },
            Frame::Response {
                id: 7,
                result: json!({"ok": true, "n": 4u64, "nested": [1, "two", null]}),
                error: None,
                bytes: None,
            },
            Frame::Response {
                id: 8,
                result: Value::Null,
                error: Some(RemoteError::new(RemoteError::NOT_FOUND, "nope")),
                bytes: None,
            },
            Frame::Notify {
                method: "process.exit".into(),
                params: json!({"channel": 3, "code": 0}),
            },
            Frame::Data {
                ch: 3,
                data: ByteBuf(b"hello\x00world".to_vec()),
            },
            Frame::Eof { ch: 3 },
            Frame::Close { ch: 3 },
        ];
        for frame in frames {
            let bytes = frame.encode().unwrap();
            assert_eq!(Frame::decode(&bytes).unwrap(), frame);
        }
    }

    #[test]
    fn data_frames_use_compact_binary_encoding() {
        let payload = vec![0xAB; 4096];
        let frame = Frame::Data {
            ch: 1,
            data: ByteBuf(payload),
        };
        let encoded = frame.encode().unwrap();
        // bin encoding adds only a few bytes of overhead (no per-byte array cost).
        assert!(encoded.len() < 4096 + 32, "encoded len {}", encoded.len());
    }

    #[test]
    fn bytebuf_accepts_json_arrays() {
        let buf: ByteBuf = serde_json::from_str("[1,2,3]").unwrap();
        assert_eq!(buf.0, vec![1, 2, 3]);
    }

    #[test]
    fn decode_rejects_garbage() {
        let err = Frame::decode(b"\xc1\xc1\xc1").unwrap_err();
        assert_eq!(err.code, RemoteError::PROTOCOL);
    }

    #[test]
    fn io_errors_map_to_filesystem_codes() {
        let nf = std::io::Error::new(std::io::ErrorKind::NotFound, "x");
        assert!(RemoteError::from_io(&nf, "stat").is_not_found());
        let pd = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "x");
        assert_eq!(RemoteError::from_io(&pd, "read").code, RemoteError::NO_PERMISSIONS);
    }
}
