//! Remote-SSH: OpenSSH client command construction, `~/.ssh/config` parsing,
//! remote platform probing and `rustcode-server` installation over SSH.
//!
//! RustCode drives the system `ssh` binary (like VS Code Remote-SSH) so
//! keys, agents, `ProxyJump` and known-hosts handling all come from the
//! user's OpenSSH setup. The tunnel runs over the SSH session's stdio.

use crate::authority::RemoteAuthority;
use crate::protocol::RemoteError;
use crate::transport::{CommandSpec, TransportSpec};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

/// Default install location of the server on the remote host.
pub const DEFAULT_REMOTE_INSTALL_DIR: &str = "~/.rustcode-server";

/// A resolved SSH destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    /// Host alias or hostname passed to `ssh` (aliases are resolved by OpenSSH itself).
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<PathBuf>,
    pub config_file: Option<PathBuf>,
    /// Extra `-o Key=Value` options.
    pub options: Vec<String>,
    /// `ssh` executable (`$RUSTCODE_SSH_BIN` or `ssh`).
    pub ssh_binary: String,
    /// Disable interactive password prompts (stdin carries the tunnel).
    pub batch_mode: bool,
    pub connect_timeout_secs: u32,
}

impl SshTarget {
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            user: None,
            port: None,
            identity_file: None,
            config_file: None,
            options: Vec::new(),
            ssh_binary: std::env::var("RUSTCODE_SSH_BIN")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "ssh".to_string()),
            batch_mode: true,
            connect_timeout_secs: 15,
        }
    }

    pub fn from_authority(authority: &RemoteAuthority) -> Option<Self> {
        match authority {
            RemoteAuthority::SshRemote { host, user, port } => {
                let mut t = Self::new(host.clone());
                t.user = user.clone();
                t.port = *port;
                Some(t)
            }
            _ => None,
        }
    }

    /// `[user@]host`
    pub fn destination(&self) -> String {
        match &self.user {
            Some(u) => format!("{u}@{}", self.host),
            None => self.host.clone(),
        }
    }

    /// Arguments that precede the destination.
    pub fn base_args(&self) -> Vec<String> {
        let mut args = vec!["-T".to_string()];
        if self.batch_mode {
            args.push("-o".into());
            args.push("BatchMode=yes".into());
        }
        args.push("-o".into());
        args.push(format!("ConnectTimeout={}", self.connect_timeout_secs));
        args.push("-o".into());
        args.push("ServerAliveInterval=15".into());
        if let Some(port) = self.port {
            args.push("-p".into());
            args.push(port.to_string());
        }
        if let Some(id) = &self.identity_file {
            args.push("-i".into());
            args.push(id.display().to_string());
        }
        if let Some(cfg) = &self.config_file {
            args.push("-F".into());
            args.push(cfg.display().to_string());
        }
        for opt in &self.options {
            args.push("-o".into());
            args.push(opt.clone());
        }
        args
    }

    /// `ssh <base args> <destination> -- <remote command>`
    pub fn command_for(&self, remote_command: &str) -> CommandSpec {
        CommandSpec::new(self.ssh_binary.clone())
            .args(self.base_args())
            .arg(self.destination())
            .arg("--")
            .arg(remote_command)
    }

    /// Tunnel transport: run the remote server in `--stdio` mode over this SSH session.
    pub fn transport(&self, server_command: &str) -> TransportSpec {
        TransportSpec::Command {
            spec: self.command_for(server_command),
            description: format!("ssh {}", self.destination()),
        }
    }
}

/// POSIX single-quote a word for a remote `sh` command line. A leading `~/` is kept
/// outside the quotes so the remote shell still expands it.
pub fn shell_quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@%".contains(&b))
    {
        return word.to_string();
    }
    if let Some(rest) = word.strip_prefix("~/") {
        return format!("~/{}", shell_quote(rest));
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// Remote path of the server binary inside an install dir.
pub fn remote_server_path(install_dir: &str) -> String {
    format!("{}/bin/rustcode-server", install_dir.trim_end_matches('/'))
}

/// Remote command that starts the server in stdio mode.
pub fn remote_server_command(server_path: &str, extra_args: &[String]) -> String {
    let mut parts = vec![shell_quote(server_path), "--stdio".to_string()];
    parts.extend(extra_args.iter().map(|a| shell_quote(a)));
    parts.join(" ")
}

/// Remote script that receives the server binary on stdin and installs it atomically.
pub fn install_script(install_dir: &str) -> String {
    let dir = install_dir.trim_end_matches('/');
    let bin = format!("{dir}/bin");
    let target = remote_server_path(dir);
    let tmp = format!("{target}.tmp");
    format!(
        "mkdir -p {bin} && cat > {tmp} && chmod +x {tmp} && mv -f {tmp} {target} && {target} --version",
        bin = shell_quote(&bin),
        tmp = shell_quote(&tmp),
        target = shell_quote(&target),
    )
}

/// Map `uname -s -m` output to Rust's `(os, arch)` naming.
pub fn parse_uname(output: &str) -> Option<(String, String)> {
    let mut parts = output.split_whitespace();
    let os = match parts.next()?.to_ascii_lowercase().as_str() {
        "linux" => "linux",
        "darwin" => "macos",
        "freebsd" => "freebsd",
        other if other.starts_with("mingw") || other.starts_with("msys") || other.starts_with("cygwin") => {
            "windows"
        }
        other => return Some((other.to_string(), parts.next().unwrap_or("").to_string())),
    };
    let arch = match parts.next()? {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        "armv7l" | "armv7" => "arm",
        "i686" | "i386" => "x86",
        other => other,
    };
    Some((os.to_string(), arch.to_string()))
}

/// Whether the local `rustcode-server` build can run on a remote platform.
pub fn platform_matches_local(os: &str, arch: &str) -> bool {
    os == std::env::consts::OS && arch == std::env::consts::ARCH
}

async fn run_ssh(target: &SshTarget, remote_command: &str, stdin: Option<&[u8]>) -> Result<std::process::Output, RemoteError> {
    let spec = target.command_for(remote_command);
    let mut cmd = tokio::process::Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| {
        RemoteError::new(RemoteError::UNAVAILABLE, format!("failed to run {}: {e}", spec.display()))
    })?;
    if let Some(input) = stdin {
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(input)
                .await
                .map_err(|e| RemoteError::from_io(&e, "ssh stdin"))?;
            drop(pipe);
        }
    }
    child
        .wait_with_output()
        .await
        .map_err(|e| RemoteError::from_io(&e, "ssh"))
}

/// Probe the remote platform with `uname -s -m`.
pub async fn probe_remote_platform(target: &SshTarget) -> Result<(String, String), RemoteError> {
    let out = run_ssh(target, "uname -s -m", None).await?;
    if !out.status.success() {
        return Err(RemoteError::new(
            RemoteError::UNAVAILABLE,
            format!(
                "ssh {} failed: {}",
                target.destination(),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_uname(&text).ok_or_else(|| {
        RemoteError::new(RemoteError::PROTOCOL, format!("unexpected uname output: {text}"))
    })
}

/// Version reported by the installed remote server, if present.
pub async fn installed_server_version(target: &SshTarget, server_path: &str) -> Option<String> {
    let out = run_ssh(target, &format!("{} --version", shell_quote(server_path)), None)
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Upload `local_binary` to `install_dir` on the remote host (same OS/arch required).
pub async fn install_server(
    target: &SshTarget,
    local_binary: &Path,
    install_dir: &str,
) -> Result<String, RemoteError> {
    let (os, arch) = probe_remote_platform(target).await?;
    if !platform_matches_local(&os, &arch) {
        return Err(RemoteError::new(
            RemoteError::UNAVAILABLE,
            format!(
                "remote host is {os}/{arch} but this rustcode-server build is {}/{}; install a matching \
                 rustcode-server at {} or set remote.SSH.serverPath",
                std::env::consts::OS,
                std::env::consts::ARCH,
                remote_server_path(install_dir)
            ),
        ));
    }
    let bytes = tokio::fs::read(local_binary)
        .await
        .map_err(|e| RemoteError::from_io(&e, "read local rustcode-server"))?;
    let out = run_ssh(target, &install_script(install_dir), Some(&bytes)).await?;
    if !out.status.success() {
        return Err(RemoteError::new(
            RemoteError::UNAVAILABLE,
            format!("install failed: {}", String::from_utf8_lossy(&out.stderr).trim()),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// One `Host` block of an OpenSSH client config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshConfigBlock {
    /// Host patterns (`*`, `?` globs; `!` negation). Empty = global options.
    pub patterns: Vec<String>,
    /// Lower-cased keyword -> value, in file order.
    pub options: Vec<(String, String)>,
}

/// Resolved options for a host alias.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedSshHost {
    pub alias: String,
    pub hostname: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<String>,
    pub proxy_jump: Option<String>,
}

/// Parsed `~/.ssh/config`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshConfig {
    pub blocks: Vec<SshConfigBlock>,
}

fn split_keyword(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let idx = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = line[..idx].to_ascii_lowercase();
    let mut value = line[idx..].trim_start_matches(|c: char| c.is_whitespace() || c == '=').trim();
    if let Some(pos) = value.find(" #") {
        value = value[..pos].trim_end();
    }
    Some((key, value.to_string()))
}

fn unquote_words(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for c in value.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// OpenSSH-style glob match (`*`, `?`).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

impl SshConfigBlock {
    pub fn matches(&self, host: &str) -> bool {
        if self.patterns.is_empty() {
            return true;
        }
        let mut matched = false;
        for pattern in &self.patterns {
            if let Some(neg) = pattern.strip_prefix('!') {
                if glob_match(neg, host) {
                    return false;
                }
            } else if glob_match(pattern, host) {
                matched = true;
            }
        }
        matched
    }
}

impl SshConfig {
    /// Parse config text. `Include` directives are resolved relative to `base_dir`.
    pub fn parse_with_base(text: &str, base_dir: Option<&Path>, depth: usize) -> Self {
        let mut config = SshConfig::default();
        let mut current = SshConfigBlock::default();
        let mut skipping_match = false;
        for line in text.lines() {
            let Some((key, value)) = split_keyword(line) else {
                continue;
            };
            match key.as_str() {
                "host" => {
                    if !current.patterns.is_empty() || !current.options.is_empty() {
                        config.blocks.push(std::mem::take(&mut current));
                    }
                    skipping_match = false;
                    current.patterns = unquote_words(&value);
                }
                "match" => {
                    if !current.patterns.is_empty() || !current.options.is_empty() {
                        config.blocks.push(std::mem::take(&mut current));
                    }
                    // `Match` criteria are not evaluated; its options are ignored.
                    skipping_match = true;
                }
                "include" if depth < 8 => {
                    for pattern in unquote_words(&value) {
                        for path in expand_include(&pattern, base_dir) {
                            if let Ok(text) = std::fs::read_to_string(&path) {
                                let nested = SshConfig::parse_with_base(&text, base_dir, depth + 1);
                                if !current.patterns.is_empty() || !current.options.is_empty() {
                                    config.blocks.push(std::mem::take(&mut current));
                                }
                                config.blocks.extend(nested.blocks);
                            }
                        }
                    }
                }
                _ if skipping_match => {}
                _ => current.options.push((key, value)),
            }
        }
        if !current.patterns.is_empty() || !current.options.is_empty() {
            config.blocks.push(current);
        }
        config
    }

    pub fn parse(text: &str) -> Self {
        Self::parse_with_base(text, None, 0)
    }

    /// Default user config path (`~/.ssh/config`).
    pub fn default_path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        Some(PathBuf::from(home).join(".ssh").join("config"))
    }

    pub fn load(path: &Path) -> Self {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        Self::parse_with_base(&text, path.parent(), 0)
    }

    pub fn load_default() -> Self {
        Self::default_path().map(|p| Self::load(&p)).unwrap_or_default()
    }

    /// Concrete host aliases suitable for a "Connect to Host..." picker.
    pub fn host_aliases(&self) -> Vec<String> {
        let mut out = Vec::new();
        for block in &self.blocks {
            for pattern in &block.patterns {
                if pattern.contains(['*', '?']) || pattern.starts_with('!') {
                    continue;
                }
                if !out.contains(pattern) {
                    out.push(pattern.clone());
                }
            }
        }
        out
    }

    /// Resolve options for `alias` with OpenSSH first-match-wins semantics.
    pub fn resolve(&self, alias: &str) -> ResolvedSshHost {
        let mut resolved = ResolvedSshHost {
            alias: alias.to_string(),
            hostname: alias.to_string(),
            ..Default::default()
        };
        let mut have_hostname = false;
        for block in self.blocks.iter().filter(|b| b.matches(alias)) {
            for (key, value) in &block.options {
                match key.as_str() {
                    "hostname" if !have_hostname => {
                        resolved.hostname = value.replace("%h", alias);
                        have_hostname = true;
                    }
                    "user" if resolved.user.is_none() => resolved.user = Some(value.clone()),
                    "port" if resolved.port.is_none() => resolved.port = value.parse().ok(),
                    "identityfile" => {
                        if !resolved.identity_files.contains(value) {
                            resolved.identity_files.push(value.clone());
                        }
                    }
                    "proxyjump" if resolved.proxy_jump.is_none() => {
                        resolved.proxy_jump = Some(value.clone())
                    }
                    _ => {}
                }
            }
        }
        resolved
    }
}

fn expand_include(pattern: &str, base_dir: Option<&Path>) -> Vec<PathBuf> {
    let expanded = if let Some(rest) = pattern.strip_prefix("~/") {
        match std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            Some(home) => PathBuf::from(home).join(rest),
            None => PathBuf::from(pattern),
        }
    } else {
        let p = PathBuf::from(pattern);
        match (p.is_absolute(), base_dir) {
            (false, Some(base)) => base.join(p),
            _ => p,
        }
    };
    let name = expanded
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if !name.contains(['*', '?']) {
        return vec![expanded];
    }
    let Some(dir) = expanded.parent() else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .map(|n| glob_match(&name, &n.to_string_lossy()))
                            .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_command_line_is_built_for_tunnel() {
        let mut t = SshTarget::new("box");
        t.ssh_binary = "ssh".into();
        t.user = Some("me".into());
        t.port = Some(2222);
        t.identity_file = Some(PathBuf::from("/k/id_ed25519"));
        let spec = t.command_for("~/.rustcode-server/bin/rustcode-server --stdio");
        assert_eq!(spec.program, "ssh");
        assert_eq!(
            spec.args,
            vec![
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=15",
                "-o",
                "ServerAliveInterval=15",
                "-p",
                "2222",
                "-i",
                "/k/id_ed25519",
                "me@box",
                "--",
                "~/.rustcode-server/bin/rustcode-server --stdio"
            ]
        );
        let auth = RemoteAuthority::parse("ssh-remote+me@box:2222").unwrap();
        let from = SshTarget::from_authority(&auth).unwrap();
        assert_eq!(from.destination(), "me@box");
        assert_eq!(from.port, Some(2222));
        assert!(SshTarget::from_authority(&RemoteAuthority::LocalServer).is_none());
    }

    #[test]
    fn shell_quoting() {
        assert_eq!(shell_quote("plain-word_1.2"), "plain-word_1.2");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("~/dir with space/x"), "~/'dir with space/x'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(
            remote_server_command("~/.rustcode-server/bin/rustcode-server", &["--node".into(), "/usr/bin/node".into()]),
            "~/.rustcode-server/bin/rustcode-server --stdio --node /usr/bin/node"
        );
    }

    #[test]
    fn install_script_is_atomic() {
        let script = install_script("~/.rustcode-server/");
        assert_eq!(
            script,
            "mkdir -p ~/.rustcode-server/bin && cat > ~/.rustcode-server/bin/rustcode-server.tmp && \
             chmod +x ~/.rustcode-server/bin/rustcode-server.tmp && mv -f ~/.rustcode-server/bin/rustcode-server.tmp \
             ~/.rustcode-server/bin/rustcode-server && ~/.rustcode-server/bin/rustcode-server --version"
        );
    }

    #[test]
    fn uname_parsing() {
        assert_eq!(parse_uname("Linux x86_64\n"), Some(("linux".into(), "x86_64".into())));
        assert_eq!(parse_uname("Darwin arm64"), Some(("macos".into(), "aarch64".into())));
        assert_eq!(parse_uname("MINGW64_NT-10.0 x86_64"), Some(("windows".into(), "x86_64".into())));
        assert_eq!(parse_uname(""), None);
        assert!(platform_matches_local(std::env::consts::OS, std::env::consts::ARCH));
        assert!(!platform_matches_local("plan9", "mips"));
    }

    #[test]
    fn ssh_config_parsing_and_resolution() {
        let text = r#"
# global
ServerAliveInterval 30

Host build-box
    HostName 10.1.2.3
    User dev
    Port 2200
    IdentityFile ~/.ssh/build

Host "quoted alias" other
  HostName=other.example.com

Host *.corp !secret.corp
    User corpuser
    ProxyJump bastion

Match host foo
    User ignored

Host *
    IdentityFile ~/.ssh/id_ed25519
    User fallback
"#;
        let cfg = SshConfig::parse(text);
        assert_eq!(cfg.host_aliases(), vec!["build-box", "quoted alias", "other"]);
        let r = cfg.resolve("build-box");
        assert_eq!(r.hostname, "10.1.2.3");
        assert_eq!(r.user.as_deref(), Some("dev"));
        assert_eq!(r.port, Some(2200));
        assert_eq!(r.identity_files, vec!["~/.ssh/build", "~/.ssh/id_ed25519"]);
        let r = cfg.resolve("web.corp");
        assert_eq!(r.user.as_deref(), Some("corpuser"));
        assert_eq!(r.proxy_jump.as_deref(), Some("bastion"));
        let r = cfg.resolve("secret.corp");
        assert_eq!(r.user.as_deref(), Some("fallback"));
        assert_eq!(r.proxy_jump, None);
        assert_eq!(cfg.resolve("other").hostname, "other.example.com");
        assert_eq!(cfg.resolve("unknown").hostname, "unknown");
    }

    #[test]
    fn ssh_config_includes_are_followed() {
        let dir = std::env::temp_dir().join(format!("rustcode-sshcfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("conf.d")).unwrap();
        std::fs::write(dir.join("conf.d/a.conf"), "Host inc-a\n  HostName a.example\n").unwrap();
        std::fs::write(dir.join("conf.d/b.conf"), "Host inc-b\n  Port 2022\n").unwrap();
        std::fs::write(dir.join("config"), "Include conf.d/*.conf\nHost main\n  User x\n").unwrap();
        let cfg = SshConfig::load(&dir.join("config"));
        assert_eq!(cfg.host_aliases(), vec!["inc-a", "inc-b", "main"]);
        assert_eq!(cfg.resolve("inc-b").port, Some(2022));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("*.corp", "a.corp"));
        assert!(glob_match("h?st", "HOST"));
        assert!(!glob_match("*.corp", "corp"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b*c", "aXXbYY"));
    }
}
