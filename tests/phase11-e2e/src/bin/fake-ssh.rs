//! Minimal OpenSSH client stand-in for loopback Remote-SSH tests.
//!
//! Accepts the same command line RustCode builds for `ssh` (`-T -o ... -p N -i K
//! [user@]host -- <remote command>`), records it to `$FAKE_SSH_LOG`, rejects hosts listed in
//! `$FAKE_SSH_REJECT_HOSTS` like a failed key exchange, and runs the remote command on the
//! local machine with its stdio connected — exactly what `sshd` does on the far side.

use std::io::Write;
use std::process::{Command, Stdio};

/// POSIX shell-word splitting with `'…'`, `"…"`, backslash escapes and `~/` expansion.
fn shell_words(line: &str) -> Vec<String> {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();
    let mut at_word_start = true;
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    cur.push(q);
                }
            }
            '"' => {
                in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => {
                            if let Some(n) = chars.next() {
                                cur.push(n);
                            }
                        }
                        _ => cur.push(q),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '~' if at_word_start && matches!(chars.peek(), Some('/') | None) => {
                in_word = true;
                cur.push_str(&home);
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
                at_word_start = true;
                continue;
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
        at_word_start = false;
    }
    if in_word {
        words.push(cur);
    }
    words
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(log) = std::env::var("FAKE_SSH_LOG") {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
            let _ = writeln!(f, "{}", args.join(" "));
        }
    }
    let Some(sep) = args.iter().position(|a| a == "--") else {
        eprintln!("fake-ssh: usage: fake-ssh [options] destination -- command");
        std::process::exit(255);
    };
    let Some(destination) = sep.checked_sub(1).map(|i| args[i].clone()) else {
        eprintln!("fake-ssh: missing destination");
        std::process::exit(255);
    };
    let host = destination.rsplit('@').next().unwrap_or_default().to_string();
    let rejected = std::env::var("FAKE_SSH_REJECT_HOSTS").unwrap_or_default();
    if rejected.split(',').any(|h| !h.is_empty() && h == host) {
        eprintln!("{destination}: Permission denied (publickey).");
        std::process::exit(255);
    }
    let words = shell_words(&args[sep + 1..].join(" "));
    let Some((program, rest)) = words.split_first() else {
        eprintln!("fake-ssh: empty remote command");
        std::process::exit(255);
    };
    let status = Command::new(program)
        .args(rest)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();
    match status {
        Ok(s) => std::process::exit(s.code().unwrap_or(255)),
        Err(e) => {
            eprintln!("fake-ssh: {program}: {e}");
            std::process::exit(127);
        }
    }
}
