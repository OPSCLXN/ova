//! Nothing is taken for a new version unless it is signed, whatever the place where they
//! are published answers; and what is signed is read without harm.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use minisign::KeyPair;
use minisign_verify::PublicKey;
use ova_net::update::Updates;

fuzz_target!(|data: &[u8]| {
    static KEYS: OnceLock<(KeyPair, Updates)> = OnceLock::new();
    let (pair, updates) = KEYS.get_or_init(|| {
        let pair = KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519).unwrap();
        let key = PublicKey::from_base64(&pair.pk.to_base64()).unwrap();
        (pair, Updates::new("nulle part", vec![key]))
    });
    let text = String::from_utf8_lossy(data);
    let (list, signature) = text.split_once('\0').unwrap_or((&text, ""));
    assert!(updates.read(list, signature).is_err(), "it is not signed");
    assert!(updates.read(signature, list).is_err(), "it is not signed");

    let signature = minisign::sign(None, &pair.sk, list.as_bytes(), None, None).unwrap();
    if let Ok(release) = updates.read(list, &signature.into_string()) {
        assert!(list.starts_with(&format!("# Ova {}", release.version)));
    }
});
