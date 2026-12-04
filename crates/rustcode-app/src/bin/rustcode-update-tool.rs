//! Release helper for the RustCode auto-updater (Phase 12 M3). See `docs/release.md`.
//!
//! ```text
//! rustcode-update-tool keygen --private-out <file>
//! rustcode-update-tool sign <manifest.json> [--key-file <file>]      (or UPDATE_SIGNING_KEY env)
//! rustcode-update-tool verify <manifest.json> [--public-key <base64>]
//! rustcode-update-tool make-delta <old-package> <new-package> <out.delta>
//! rustcode-update-tool apply-delta <old-package> <delta> <out-package>
//! rustcode-update-tool manifest --version <v> --base-url <url> --out <manifest.json>
//!     [--notes-file <file>] [--pub-date <YYYY-MM-DD>]
//!     --platform <key>=<package> ...  [--delta <key>:<from-version>=<delta-file> ...]
//! ```
//!
//! Private keys are the base64 32-byte Ed25519 seed; public keys are base64 32 bytes (the format
//! of `resources/update-public-key.txt`).

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use rustcode_app::updater::{
    delta, parse_public_key, verify_manifest, ArtifactRef, PlatformRelease, UpdateManifest,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: rustcode-update-tool <keygen|sign|verify|make-delta|apply-delta|manifest> [args]
  keygen --private-out <file>
  sign <manifest.json> [--key-file <file>]            (default key: $UPDATE_SIGNING_KEY)
  verify <manifest.json> [--public-key <base64>]      (default: embedded key)
  make-delta <old-package> <new-package> <out.delta>
  apply-delta <old-package> <delta> <out-package>
  manifest --version <v> --base-url <url> --out <file> [--notes-file <f>] [--pub-date <d>]
           --platform <key>=<package> ... [--delta <key>:<from-version>=<delta-file> ...]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let Some((command, rest)) = args.split_first() else {
        return Err(USAGE.to_string());
    };
    match command.as_str() {
        "keygen" => keygen(rest),
        "sign" => sign(rest),
        "verify" => verify(rest),
        "make-delta" => make_delta(rest),
        "apply-delta" => apply_delta(rest),
        "manifest" => manifest(rest),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command '{other}'\n{USAGE}")),
    }
}

type ParsedArgs = (Vec<String>, Vec<(String, String)>);

/// Split `args` into positional values and `--flag value` pairs (flags may repeat).
fn parse(args: &[String]) -> Result<ParsedArgs, String> {
    let mut positional = Vec::new();
    let mut flags = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(name) = arg.strip_prefix("--") {
            let value = iter
                .next()
                .ok_or_else(|| format!("--{name} needs a value"))?;
            flags.push((name.to_string(), value.clone()));
        } else {
            positional.push(arg.clone());
        }
    }
    Ok((positional, flags))
}

fn flag<'a>(flags: &'a [(String, String)], name: &str) -> Option<&'a str> {
    flags
        .iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn load_signing_key(flags: &[(String, String)]) -> Result<SigningKey, String> {
    let encoded = match flag(flags, "key-file") {
        Some(path) => String::from_utf8(read(path)?).map_err(|_| "key file is not UTF-8".to_string())?,
        None => std::env::var("UPDATE_SIGNING_KEY")
            .map_err(|_| "no --key-file given and UPDATE_SIGNING_KEY is not set".to_string())?,
    };
    let bytes = BASE64
        .decode(encoded.trim())
        .map_err(|e| format!("signing key is not base64: {e}"))?;
    let seed: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| format!("signing key must be 32 bytes, got {}", bytes.len()))?;
    Ok(SigningKey::from_bytes(&seed))
}

fn keygen(args: &[String]) -> Result<(), String> {
    let (_, flags) = parse(args)?;
    let out = flag(&flags, "private-out").ok_or("keygen needs --private-out <file>")?;
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).map_err(|e| format!("OS random number generator failed: {e}"))?;
    let key = SigningKey::from_bytes(&seed);
    write(Path::new(out), format!("{}\n", BASE64.encode(seed)).as_bytes())?;
    println!("{}", BASE64.encode(key.verifying_key().to_bytes()));
    eprintln!(
        "private key written to {out}; store it as the UPDATE_SIGNING_KEY secret and delete the file.\n\
         The line above is the public key for resources/update-public-key.txt."
    );
    Ok(())
}

fn sign(args: &[String]) -> Result<(), String> {
    let (positional, flags) = parse(args)?;
    let manifest_path = positional.first().ok_or("sign needs <manifest.json>")?;
    let key = load_signing_key(&flags)?;
    let bytes = read(manifest_path)?;
    // Refuse to sign something the updater could not parse.
    serde_json::from_slice::<UpdateManifest>(&bytes).map_err(|e| format!("invalid manifest: {e}"))?;
    let signature = BASE64.encode(key.sign(&bytes).to_bytes());
    let sig_path = PathBuf::from(format!("{manifest_path}.sig"));
    write(&sig_path, format!("{signature}\n").as_bytes())?;
    println!("wrote {}", sig_path.display());
    Ok(())
}

fn verify(args: &[String]) -> Result<(), String> {
    let (positional, flags) = parse(args)?;
    let manifest_path = positional.first().ok_or("verify needs <manifest.json>")?;
    let key = match flag(&flags, "public-key") {
        Some(raw) => parse_public_key(raw).map_err(|e| e.to_string())?,
        None => rustcode_app::updater::embedded_public_key(),
    }
    .ok_or("no public key: pass --public-key or build with resources/update-public-key.txt")?;
    let bytes = read(manifest_path)?;
    let sig = String::from_utf8(read(&format!("{manifest_path}.sig"))?)
        .map_err(|_| "signature file is not UTF-8".to_string())?;
    let manifest = verify_manifest(&bytes, &sig, &key).map_err(|e| e.to_string())?;
    println!(
        "OK: {} {} ({} platforms)",
        manifest_path,
        manifest.version,
        manifest.platforms.len()
    );
    Ok(())
}

fn make_delta(args: &[String]) -> Result<(), String> {
    let (positional, _) = parse(args)?;
    let [old, new, out] = positional.as_slice() else {
        return Err("make-delta needs <old-package> <new-package> <out.delta>".to_string());
    };
    let delta_bytes = delta::make_delta(&read(old)?, &read(new)?);
    write(Path::new(out), &delta_bytes)?;
    println!("wrote {out} ({} bytes)", delta_bytes.len());
    Ok(())
}

fn apply_delta(args: &[String]) -> Result<(), String> {
    let (positional, _) = parse(args)?;
    let [old, delta_path, out] = positional.as_slice() else {
        return Err("apply-delta needs <old-package> <delta> <out-package>".to_string());
    };
    let result = delta::apply_delta(&read(old)?, &read(delta_path)?).map_err(|e| e.to_string())?;
    write(Path::new(out), &result)?;
    println!("wrote {out} ({} bytes)", result.len());
    Ok(())
}

fn artifact_for(path: &str, base_url: &str) -> Result<ArtifactRef, String> {
    let bytes = read(path)?;
    let file_name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{path} has no file name"))?;
    Ok(ArtifactRef {
        url: format!("{}/{file_name}", base_url.trim_end_matches('/')),
        sha256: delta::sha256_hex(&bytes),
        size: bytes.len() as u64,
    })
}

fn manifest(args: &[String]) -> Result<(), String> {
    let (_, flags) = parse(args)?;
    let version = flag(&flags, "version").ok_or("manifest needs --version")?;
    let base_url = flag(&flags, "base-url").ok_or("manifest needs --base-url")?;
    let out = flag(&flags, "out").ok_or("manifest needs --out")?;
    let notes = match flag(&flags, "notes-file") {
        Some(path) => String::from_utf8(read(path)?).map_err(|_| "notes file is not UTF-8".to_string())?,
        None => String::new(),
    };
    let pub_date = flag(&flags, "pub-date").unwrap_or("").to_string();

    let mut platforms: BTreeMap<String, PlatformRelease> = BTreeMap::new();
    for (name, value) in &flags {
        if name != "platform" {
            continue;
        }
        let (key, path) = value
            .split_once('=')
            .ok_or_else(|| format!("--platform expects <key>=<package>, got '{value}'"))?;
        platforms.insert(
            key.to_string(),
            PlatformRelease {
                package: artifact_for(path, base_url)?,
                deltas: BTreeMap::new(),
            },
        );
    }
    if platforms.is_empty() {
        return Err("manifest needs at least one --platform <key>=<package>".to_string());
    }
    for (name, value) in &flags {
        if name != "delta" {
            continue;
        }
        let (target, path) = value
            .split_once('=')
            .ok_or_else(|| format!("--delta expects <key>:<from>=<file>, got '{value}'"))?;
        let (key, from) = target
            .split_once(':')
            .ok_or_else(|| format!("--delta expects <key>:<from>=<file>, got '{value}'"))?;
        let release = platforms
            .get_mut(key)
            .ok_or_else(|| format!("--delta for unknown platform '{key}'"))?;
        release
            .deltas
            .insert(from.to_string(), artifact_for(path, base_url)?);
    }

    let manifest = UpdateManifest {
        version: version.trim_start_matches('v').to_string(),
        pub_date,
        notes,
        platforms,
    };
    let json = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    write(Path::new(out), &json)?;
    println!("wrote {out}");
    Ok(())
}
