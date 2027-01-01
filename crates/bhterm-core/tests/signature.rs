//! Only BiswasHost's signature of exactly this BHTerminal file passes.

use base64::Engine;
use bhterm_core::signature::{signature_ok, signature_ok_with, signed_message};
use ed25519_dalek::{Signer, SigningKey};
use sha2::Digest;

const NAME: &str = "BHTerminal-2.1.0-universal.pkg";

fn digest(data: &[u8]) -> [u8; 32] {
    sha2::Sha256::digest(data).into()
}

fn sign(key: &SigningKey, message: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(key.sign(message).to_bytes())
}

#[test]
fn a_good_signature_passes_and_every_change_breaks_it() {
    let key = SigningKey::from_bytes(&[7; 32]);
    let public = key.verifying_key().to_bytes();
    let file = digest(b"installer");
    let good = sign(&key, &signed_message(NAME, &file));

    assert!(signature_ok_with(&public, NAME, &file, &good));
    assert!(signature_ok_with(&public, NAME, &file, &format!("{good}\n")), "the .sig file ends in a newline");

    assert!(!signature_ok_with(&public, NAME, &digest(b"installer!"), &good), "other bytes");
    assert!(!signature_ok_with(&public, "BHTerminal-9.9.9-universal.pkg", &file, &good), "other name");
    assert!(!signature_ok_with(&SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes(), NAME, &file, &good), "other key");
    for rubbish in ["", "not base64!", "AAAA"] {
        assert!(!signature_ok_with(&public, NAME, &file, rubbish));
    }
}

/// The key is shared by all BH apps, the label is not.
#[test]
fn another_bh_apps_signature_does_not_pass() {
    let key = SigningKey::from_bytes(&[7; 32]);
    let public = key.verifying_key().to_bytes();
    let file = digest(b"installer");
    let ours = signed_message(NAME, &file);
    assert!(ours.starts_with(b"BHTerminal release installer v1\0"));
    let mut theirs = b"BHServe release installer v1\0".to_vec();
    theirs.extend_from_slice(&ours[b"BHTerminal release installer v1\0".len()..]);
    assert!(!signature_ok_with(&public, NAME, &file, &sign(&key, &theirs)));
}

#[test]
fn the_built_in_key_refuses_everybody_else() {
    let file = digest(b"installer");
    let stranger = sign(&SigningKey::from_bytes(&[7; 32]), &signed_message(NAME, &file));
    assert!(!signature_ok(NAME, &file, &stranger));
}
