//! Remote authorities and `vscode-remote://` URIs.
//!
//! Supported authorities (VS Code-compatible spellings):
//! - `ssh-remote+[user@]host[:port]`
//! - `wsl+<distro>` — Windows Subsystem for Linux distribution
//! - `dev-container+<hex>` where `<hex>` encodes either the local folder path or a JSON
//!   object `{"hostPath": "...", "configFile": "..."}`
//! - `attached-container+<hex>` encoding `{"containerName": "/name"}`
//! - `tcp+host:port` — direct connection to a `rustcode-server --listen` instance
//! - `tls+host:port` — TLS-encrypted connection to a `rustcode-server --listen` instance
//! - `local-server` — loopback `rustcode-server` child process (testing)

use serde_json::Value;
use std::fmt;
use std::path::PathBuf;

pub const REMOTE_SCHEME: &str = "vscode-remote";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RemoteAuthority {
    SshRemote {
        host: String,
        user: Option<String>,
        port: Option<u16>,
    },
    Wsl {
        distro: String,
    },
    DevContainer {
        local_folder: PathBuf,
        config_file: Option<PathBuf>,
    },
    AttachedContainer {
        container: String,
    },
    Tcp {
        host: String,
        port: u16,
    },
    Tls {
        host: String,
        port: u16,
    },
    LocalServer,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid remote authority '{input}': {reason}")]
pub struct AuthorityParseError {
    pub input: String,
    pub reason: String,
}

fn err(input: &str, reason: impl Into<String>) -> AuthorityParseError {
    AuthorityParseError {
        input: input.to_string(),
        reason: reason.into(),
    }
}

/// Lowercase hex encoding (VS Code encodes dev-container descriptors this way).
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let digit = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    text.as_bytes()
        .chunks(2)
        .map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?))
        .collect()
}

/// Minimal percent-decoding for URI components.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(v) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(hex_decode)
            {
                out.push(v[0]);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Percent-encode characters that are not safe in a URI path.
pub fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Validate a WSL distribution name against CLI option injection, NUL bytes, path traversal,
/// and shell metacharacters.
pub fn validate_wsl_distro_name(distro: &str) -> Result<(), String> {
    if distro.is_empty() {
        return Err("empty WSL distro name".to_string());
    }
    if distro.len() > 128 {
        return Err("WSL distro name exceeds 128 bytes".to_string());
    }
    if distro.starts_with('-') {
        return Err("WSL distro name must not start with '-' (option injection)".to_string());
    }
    if distro == "." || distro == ".." || distro.contains("..") {
        return Err("WSL distro name must not contain path traversal segments".to_string());
    }
    let first = distro.as_bytes()[0];
    if !first.is_ascii_alphanumeric() {
        return Err(format!(
            "WSL distro name '{distro}' must start with an ASCII letter or digit"
        ));
    }
    for ch in distro.chars() {
        if ch == '\0' || ch.is_control() {
            return Err("WSL distro name contains NUL or control character".to_string());
        }
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')) {
            return Err(format!(
                "WSL distro name '{distro}' contains disallowed character '{ch}'"
            ));
        }
    }
    Ok(())
}

impl RemoteAuthority {
    /// Parse an authority string such as `ssh-remote+me@build-box:2222`.
    pub fn parse(input: &str) -> Result<Self, AuthorityParseError> {
        let decoded = percent_decode(input.trim());
        if decoded == "local-server" {
            return Ok(Self::LocalServer);
        }
        let (kind, rest) = decoded
            .split_once('+')
            .ok_or_else(|| err(input, "expected '<kind>+<target>'"))?;
        if rest.is_empty() {
            return Err(err(input, "empty target"));
        }
        match kind {
            "ssh-remote" => {
                let (user, host_port) = match rest.rsplit_once('@') {
                    Some((u, hp)) => (Some(u.to_string()), hp),
                    None => (None, rest),
                };
                let (host, port) = split_host_port(host_port);
                if host.is_empty() {
                    return Err(err(input, "missing host"));
                }
                let port = match port {
                    Some(p) => Some(p.parse::<u16>().map_err(|_| err(input, "invalid port"))?),
                    None => None,
                };
                Ok(Self::SshRemote {
                    host: host.to_string(),
                    user: user.filter(|u| !u.is_empty()),
                    port,
                })
            }
            "wsl" => {
                validate_wsl_distro_name(rest).map_err(|reason| err(input, reason))?;
                Ok(Self::Wsl {
                    distro: rest.to_string(),
                })
            }
            "dev-container" => {
                let raw = hex_decode(rest)
                    .and_then(|b| String::from_utf8(b).ok())
                    .ok_or_else(|| err(input, "dev-container descriptor must be hex-encoded"))?;
                if raw.trim_start().starts_with('{') {
                    let v: Value = serde_json::from_str(&raw).map_err(|e| err(input, e.to_string()))?;
                    let host_path = v
                        .get("hostPath")
                        .and_then(Value::as_str)
                        .ok_or_else(|| err(input, "descriptor missing hostPath"))?;
                    let config_file = match v.get("configFile") {
                        Some(Value::String(s)) => Some(PathBuf::from(s)),
                        Some(Value::Object(map)) => map
                            .get("fsPath")
                            .or_else(|| map.get("path"))
                            .and_then(Value::as_str)
                            .map(PathBuf::from),
                        _ => None,
                    };
                    Ok(Self::DevContainer {
                        local_folder: PathBuf::from(host_path),
                        config_file,
                    })
                } else {
                    Ok(Self::DevContainer {
                        local_folder: PathBuf::from(raw),
                        config_file: None,
                    })
                }
            }
            "attached-container" => {
                let raw = hex_decode(rest)
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_else(|| rest.to_string());
                let container = if raw.trim_start().starts_with('{') {
                    let v: Value = serde_json::from_str(&raw).map_err(|e| err(input, e.to_string()))?;
                    v.get("containerName")
                        .and_then(Value::as_str)
                        .ok_or_else(|| err(input, "descriptor missing containerName"))?
                        .trim_start_matches('/')
                        .to_string()
                } else {
                    raw
                };
                Ok(Self::AttachedContainer { container })
            }
            "tcp" => {
                let (host, port) = split_host_port(rest);
                if host.is_empty() {
                    return Err(err(input, "missing host"));
                }
                let port = port
                    .ok_or_else(|| err(input, "tcp authority requires a port"))?
                    .parse::<u16>()
                    .map_err(|_| err(input, "invalid port"))?;
                Ok(Self::Tcp {
                    host: host.to_string(),
                    port,
                })
            }
            "tls" => {
                let (host, port) = split_host_port(rest);
                if host.is_empty() {
                    return Err(err(input, "missing host"));
                }
                let port = port
                    .ok_or_else(|| err(input, "tls authority requires a port"))?
                    .parse::<u16>()
                    .map_err(|_| err(input, "invalid port"))?;
                Ok(Self::Tls {
                    host: host.to_string(),
                    port,
                })
            }
            other => Err(err(input, format!("unsupported remote kind '{other}'"))),
        }
    }

    /// Canonical authority string (what goes after `vscode-remote://`, unencoded).
    pub fn to_authority_string(&self) -> String {
        match self {
            Self::SshRemote { host, user, port } => {
                let mut s = String::from("ssh-remote+");
                if let Some(u) = user {
                    s.push_str(u);
                    s.push('@');
                }
                s.push_str(host);
                if let Some(p) = port {
                    s.push_str(&format!(":{p}"));
                }
                s
            }
            Self::Wsl { distro } => format!("wsl+{distro}"),
            Self::DevContainer {
                local_folder,
                config_file,
            } => {
                let mut obj = serde_json::Map::new();
                obj.insert(
                    "hostPath".into(),
                    Value::String(local_folder.display().to_string()),
                );
                if let Some(cfg) = config_file {
                    obj.insert("configFile".into(), Value::String(cfg.display().to_string()));
                }
                format!(
                    "dev-container+{}",
                    hex_encode(Value::Object(obj).to_string().as_bytes())
                )
            }
            Self::AttachedContainer { container } => {
                let json = serde_json::json!({ "containerName": format!("/{container}") });
                format!("attached-container+{}", hex_encode(json.to_string().as_bytes()))
            }
            Self::Tcp { host, port } => format!("tcp+{host}:{port}"),
            Self::Tls { host, port } => format!("tls+{host}:{port}"),
            Self::LocalServer => "local-server".to_string(),
        }
    }

    /// Short kind name as shown by VS Code (`ssh-remote`, `wsl`, `dev-container`, ...).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SshRemote { .. } => "ssh-remote",
            Self::Wsl { .. } => "wsl",
            Self::DevContainer { .. } => "dev-container",
            Self::AttachedContainer { .. } => "attached-container",
            Self::Tcp { .. } => "tcp",
            Self::Tls { .. } => "tls",
            Self::LocalServer => "local-server",
        }
    }

    /// Label for the status bar remote indicator / window title, e.g. `SSH: build-box`.
    pub fn label(&self) -> String {
        match self {
            Self::SshRemote { host, .. } => format!("SSH: {host}"),
            Self::Wsl { distro } => format!("WSL: {distro}"),
            Self::DevContainer { local_folder, .. } => {
                let name = local_folder
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| local_folder.display().to_string());
                format!("Dev Container: {name}")
            }
            Self::AttachedContainer { container } => format!("Container: {container}"),
            Self::Tcp { host, port } => format!("Tunnel: {host}:{port}"),
            Self::Tls { host, port } => format!("Tunnel (TLS): {host}:{port}"),
            Self::LocalServer => "Local Server".to_string(),
        }
    }
}

fn split_host_port(input: &str) -> (&str, Option<&str>) {
    // IPv6 literal: [::1]:22
    if let Some(rest) = input.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            return (host, tail.strip_prefix(':'));
        }
    }
    match input.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') && p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
            (h, Some(p))
        }
        _ => (input, None),
    }
}

impl fmt::Display for RemoteAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_authority_string())
    }
}

/// A `vscode-remote://<authority>/<path>` URI.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteUri {
    pub authority: RemoteAuthority,
    /// Remote path in POSIX form (`/home/me/x`) or Windows drive form (`/c:/Users/me`).
    pub path: String,
}

impl RemoteUri {
    pub fn new(authority: RemoteAuthority, path: impl Into<String>) -> Self {
        let mut path = path.into().replace('\\', "/");
        if !path.starts_with('/') {
            path.insert(0, '/');
        }
        Self { authority, path }
    }

    pub fn parse(uri: &str) -> Result<Self, AuthorityParseError> {
        let rest = uri
            .strip_prefix("vscode-remote://")
            .ok_or_else(|| err(uri, "expected vscode-remote:// URI"))?;
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let authority = RemoteAuthority::parse(authority)?;
        Ok(Self::new(authority, percent_decode(path)))
    }

    /// Parse a workspace path of the form `vscode-remote://<authority>/<raw path>` whose
    /// path part is *not* percent-encoded (as carried in workbench `PathBuf`s).
    pub fn parse_workspace_path(text: &str) -> Result<Self, AuthorityParseError> {
        let normalized = text.replace('\\', "/");
        let rest = normalized
            .strip_prefix("vscode-remote://")
            .ok_or_else(|| err(text, "expected vscode-remote:// path"))?;
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        Ok(Self::new(RemoteAuthority::parse(authority)?, path))
    }

    /// Whether a string is a `vscode-remote://` URI.
    pub fn is_remote_uri(text: &str) -> bool {
        text.starts_with("vscode-remote://")
    }

    /// Filesystem path as understood by the remote server (strips the leading `/` before a
    /// Windows drive letter).
    pub fn remote_path(&self) -> String {
        let p = self.path.as_str();
        let bytes = p.as_bytes();
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
            p[1..].to_string()
        } else {
            p.to_string()
        }
    }

    /// `file://` URI as seen by processes running on the remote host (LSP/DAP servers).
    pub fn to_remote_file_uri(&self) -> String {
        format!("file://{}", percent_encode_path(&self.path))
    }

    /// Build a `RemoteUri` back from a `file://` URI reported by a remote language server.
    pub fn from_remote_file_uri(authority: &RemoteAuthority, file_uri: &str) -> Option<Self> {
        let path = file_uri.strip_prefix("file://")?;
        Some(Self::new(authority.clone(), percent_decode(path)))
    }

    pub fn join(&self, child: &str) -> Self {
        let mut path = self.path.trim_end_matches('/').to_string();
        for part in child.split(['/', '\\']).filter(|p| !p.is_empty()) {
            path.push('/');
            path.push_str(part);
        }
        if path.is_empty() {
            path.push('/');
        }
        Self {
            authority: self.authority.clone(),
            path,
        }
    }

    pub fn file_name(&self) -> Option<&str> {
        self.path.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty())
    }
}

impl fmt::Display for RemoteUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let authority = self.authority.to_authority_string().replace('+', "%2B");
        write!(f, "vscode-remote://{}{}", authority, percent_encode_path(&self.path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_authorities() {
        assert_eq!(
            RemoteAuthority::parse("ssh-remote+build-box").unwrap(),
            RemoteAuthority::SshRemote {
                host: "build-box".into(),
                user: None,
                port: None
            }
        );
        assert_eq!(
            RemoteAuthority::parse("ssh-remote%2Bme@10.0.0.5:2222").unwrap(),
            RemoteAuthority::SshRemote {
                host: "10.0.0.5".into(),
                user: Some("me".into()),
                port: Some(2222)
            }
        );
        assert_eq!(
            RemoteAuthority::parse("ssh-remote+[::1]:22").unwrap(),
            RemoteAuthority::SshRemote {
                host: "::1".into(),
                user: None,
                port: Some(22)
            }
        );
        assert!(RemoteAuthority::parse("ssh-remote+h:notaport").is_ok_and(|a| matches!(a, RemoteAuthority::SshRemote { port: None, .. })));
        assert!(RemoteAuthority::parse("ssh-remote+").is_err());
        assert!(RemoteAuthority::parse("unknown+Ubuntu").is_err());
    }

    #[test]
    fn parses_wsl_authorities_and_rejects_injection() {
        let ubuntu = RemoteAuthority::parse("wsl+Ubuntu").unwrap();
        assert_eq!(
            ubuntu,
            RemoteAuthority::Wsl {
                distro: "Ubuntu".into()
            }
        );
        assert_eq!(ubuntu.kind(), "wsl");
        assert_eq!(ubuntu.label(), "WSL: Ubuntu");
        assert_eq!(ubuntu.to_authority_string(), "wsl+Ubuntu");

        let uri = RemoteUri::parse("vscode-remote://wsl+Ubuntu-22.04/home/user/proj").unwrap();
        assert_eq!(
            uri.authority,
            RemoteAuthority::Wsl {
                distro: "Ubuntu-22.04".into()
            }
        );
        assert_eq!(uri.remote_path(), "/home/user/proj");
        assert_eq!(
            RemoteUri::parse("vscode-remote://wsl%2BopenSUSE_Tumbleweed/srv/app")
                .unwrap()
                .authority,
            RemoteAuthority::Wsl {
                distro: "openSUSE_Tumbleweed".into()
            }
        );

        for bad in [
            "wsl+",
            "wsl+-exec",
            "wsl+--distribution",
            "wsl+Ubuntu;id",
            "wsl+Ubuntu|sh",
            "wsl+Ubuntu&calc",
            "wsl+Ubuntu$(whoami)",
            "wsl+Ubuntu`id`",
            "wsl+Ubuntu%00x",
            "wsl+../etc",
            "wsl+Ubuntu/sub",
            "wsl+Ubuntu\\sub",
            "wsl+Ubuntu space",
            "wsl+.",
            "wsl+..",
        ] {
            assert!(
                RemoteAuthority::parse(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn dev_container_descriptor_roundtrips() {
        let a = RemoteAuthority::DevContainer {
            local_folder: PathBuf::from("/home/me/proj"),
            config_file: Some(PathBuf::from("/home/me/proj/.devcontainer/devcontainer.json")),
        };
        let s = a.to_authority_string();
        assert!(s.starts_with("dev-container+7b"));
        assert_eq!(RemoteAuthority::parse(&s).unwrap(), a);
        // Legacy form: hex of the bare folder path.
        let legacy = format!("dev-container+{}", hex_encode(b"/work/app"));
        assert_eq!(
            RemoteAuthority::parse(&legacy).unwrap(),
            RemoteAuthority::DevContainer {
                local_folder: PathBuf::from("/work/app"),
                config_file: None
            }
        );
        assert_eq!(a.label(), "Dev Container: proj");
    }

    #[test]
    fn attached_container_and_tcp() {
        let a = RemoteAuthority::AttachedContainer {
            container: "web".into(),
        };
        assert_eq!(RemoteAuthority::parse(&a.to_authority_string()).unwrap(), a);
        assert_eq!(
            RemoteAuthority::parse("tcp+127.0.0.1:8123").unwrap(),
            RemoteAuthority::Tcp {
                host: "127.0.0.1".into(),
                port: 8123
            }
        );
        assert!(RemoteAuthority::parse("tcp+127.0.0.1").is_err());
        assert_eq!(
            RemoteAuthority::parse("tls+dev.example.com:8443").unwrap(),
            RemoteAuthority::Tls {
                host: "dev.example.com".into(),
                port: 8443
            }
        );
        assert_eq!(
            RemoteAuthority::Tls {
                host: "dev.example.com".into(),
                port: 8443
            }
            .label(),
            "Tunnel (TLS): dev.example.com:8443"
        );
        assert!(RemoteAuthority::parse("tls+dev.example.com").is_err());
        assert_eq!(RemoteAuthority::parse("local-server").unwrap(), RemoteAuthority::LocalServer);
    }

    #[test]
    fn remote_uris_roundtrip() {
        let uri = RemoteUri::parse("vscode-remote://ssh-remote%2Bbox/home/me/my%20proj/src/main.rs").unwrap();
        assert_eq!(uri.path, "/home/me/my proj/src/main.rs");
        assert_eq!(uri.remote_path(), "/home/me/my proj/src/main.rs");
        assert_eq!(uri.file_name(), Some("main.rs"));
        assert_eq!(
            uri.to_string(),
            "vscode-remote://ssh-remote%2Bbox/home/me/my%20proj/src/main.rs"
        );
        assert_eq!(RemoteUri::parse(&uri.to_string()).unwrap(), uri);
        assert_eq!(uri.to_remote_file_uri(), "file:///home/me/my%20proj/src/main.rs");
        let back = RemoteUri::from_remote_file_uri(&uri.authority, &uri.to_remote_file_uri()).unwrap();
        assert_eq!(back, uri);
    }

    #[test]
    fn windows_remote_paths() {
        let uri = RemoteUri::new(RemoteAuthority::LocalServer, r"C:\Users\me\proj");
        assert_eq!(uri.path, "/C:/Users/me/proj");
        assert_eq!(uri.remote_path(), "C:/Users/me/proj");
        assert_eq!(uri.join("src\\lib.rs").remote_path(), "C:/Users/me/proj/src/lib.rs");
    }

    #[test]
    fn hex_and_percent_helpers() {
        assert_eq!(hex_decode(&hex_encode(b"\x00\xffab")).unwrap(), b"\x00\xffab");
        assert!(hex_decode("abc").is_none());
        assert!(hex_decode("zz").is_none());
        assert_eq!(percent_decode("a%20b%2Bc%"), "a b+c%");
        assert_eq!(percent_encode_path("/a b/ü"), "/a%20b/%C3%BC");
    }
}
