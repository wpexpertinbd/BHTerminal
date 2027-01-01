//! BiswasHost's signature on a release file.
//!
//! Every installer has a `<name>.sig` beside it: base64 of an Ed25519
//! signature over the app's label, the file's name and its SHA-256. The
//! private key never leaves the publisher's own computer, so somebody who can
//! upload to the GitHub release still cannot make an installer the app opens.

/// The public half of the key that signs the updates of every BH desktop app.
pub const SIGNING_KEY: [u8; 32] = include!("update_key.in");

/// Per app: the key is shared, so without this another BH app's signed
/// installer would pass here too.
const LABEL: &[u8] = b"BHTerminal release installer v1\0";

/// What is signed: the app, the file's name (and so its version), its checksum.
pub fn signed_message(name: &str, sha256: &[u8; 32]) -> Vec<u8> {
    let mut message = LABEL.to_vec();
    message.extend_from_slice(name.as_bytes());
    message.push(0);
    message.extend_from_slice(sha256);
    message
}

/// True only for BiswasHost's own signature of exactly this file.
pub fn signature_ok(name: &str, sha256: &[u8; 32], signature: &str) -> bool {
    signature_ok_with(&SIGNING_KEY, name, sha256, signature)
}

/// The check itself, with the key given, so a test can sign with a key of its own.
pub fn signature_ok_with(key: &[u8; 32], name: &str, sha256: &[u8; 32], signature: &str) -> bool {
    use base64::Engine;
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(signature.trim()) else { return false };
    let Ok(signature) = ed25519_dalek::Signature::from_slice(&raw) else { return false };
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(key) else { return false };
    key.verify_strict(&signed_message(name, sha256), &signature).is_ok()
}
