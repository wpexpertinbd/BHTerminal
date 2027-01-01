//! Signs a release for the in-app updater. Runs on the publisher's computer
//! only; `scripts/sign-release.sh` is what calls it.
//!
//!   release_sign sign-sums <secret-key-file> <SHA256SUMS> <out-dir>
//!       Writes <out-dir>/<name>.sig for every "<64 hex>  <name>" line. A
//!       signature covers only the name and the SHA-256, so the installers
//!       themselves are not needed; the caller must have compared the sums
//!       with the published files.
//!   release_sign verify-sums <SHA256SUMS> <dir>
//!       Checks those signatures with the app's own verifier and built-in key.

use base64::Engine;
use bhterm_core::signature::{signature_ok, signed_message, SIGNING_KEY};
use ed25519_dalek::Signer;
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["sign-sums", key, sums, out] => sign_sums(key, sums, out),
        ["verify-sums", sums, dir] => verify_sums(sums, dir),
        _ => die("usage: release_sign sign-sums <key> <SHA256SUMS> <out-dir> | verify-sums <SHA256SUMS> <dir>"),
    }
}

fn die(message: &str) -> ! {
    eprintln!("release_sign: {message}");
    std::process::exit(1)
}

/// (name, sha256) per line; anything odd stops the whole run.
fn read_sums(path: &str) -> Vec<(String, [u8; 32])> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| die(&format!("{path}: {e}")));
    let mut out: Vec<(String, [u8; 32])> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Some((hex, name)) = line.split_once("  ") else { die(&format!("bad line: {line}")) };
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            die(&format!("bad checksum: {line}"));
        }
        if name.is_empty() || name.starts_with('.') || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)) {
            die(&format!("bad file name: {line}"));
        }
        if out.iter().any(|(n, _)| n == name) {
            die(&format!("listed twice: {name}"));
        }
        let mut digest = [0u8; 32];
        for (i, byte) in digest.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
        }
        out.push((name.to_string(), digest));
    }
    if out.is_empty() {
        die("the list is empty");
    }
    out
}

fn sign_sums(key_file: &str, sums: &str, out: &str) {
    let seed = std::fs::read(key_file).unwrap_or_else(|e| die(&format!("{key_file}: {e}")));
    let Ok(seed) = <[u8; 32]>::try_from(seed) else { die("the key file must hold exactly 32 bytes") };
    let key = ed25519_dalek::SigningKey::from_bytes(&seed);
    if key.verifying_key().to_bytes() != SIGNING_KEY {
        die("this key does not match the public key built into BHTerminal");
    }
    for (name, digest) in read_sums(sums) {
        let signature = base64::engine::general_purpose::STANDARD
            .encode(key.sign(&signed_message(&name, &digest)).to_bytes());
        if !signature_ok(&name, &digest, &signature) {
            die(&format!("{name}: the new signature does not verify"));
        }
        let file = Path::new(out).join(format!("{name}.sig"));
        std::fs::write(&file, format!("{signature}\n")).unwrap_or_else(|e| die(&format!("{}: {e}", file.display())));
        println!("signed {name}");
    }
}

fn verify_sums(sums: &str, dir: &str) {
    for (name, digest) in read_sums(sums) {
        let signature = std::fs::read_to_string(Path::new(dir).join(format!("{name}.sig"))).unwrap_or_default();
        if !signature_ok(&name, &digest, &signature) {
            die(&format!("{name}.sig does not match"));
        }
        println!("verified {name}");
    }
}
