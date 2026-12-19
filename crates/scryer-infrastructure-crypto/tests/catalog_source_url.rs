//! The catalog source port accepts the envelope this crate writes, and only
//! that: `EncryptedSourceUrl` checks its form without depending on this
//! crate, so this test ties the two together.

use scryer_application::catalog_sources::ports::{
    ENCRYPTED_URL_MIN_BYTES, ENCRYPTED_URL_PREFIX, EncryptedSourceUrl,
};
use scryer_infrastructure_crypto::{EncryptionKey, decrypt_value, encrypt_value, is_encrypted};

#[test]
fn the_real_encryption_output_is_a_source_url() {
    let key = EncryptionKey::from_bytes([7; 32]);
    for clear in [
        "https://example.invalid/list.m3u",
        "http://user:pass@example.invalid:8080/get.php?type=m3u_plus",
        "x",
    ] {
        let sealed = encrypt_value(&key, clear).expect("encrypts");
        assert!(is_encrypted(&sealed));
        assert!(sealed.starts_with(ENCRYPTED_URL_PREFIX));
        let url = EncryptedSourceUrl::parse(sealed.clone()).expect("the port accepts the envelope");
        assert_eq!(url.stored(), sealed);
        assert_eq!(decrypt_value(&key, url.stored()).expect("decrypts"), clear);
        // What the encryption helper would hand back unchanged is refused.
        assert!(EncryptedSourceUrl::parse(clear.to_owned()).is_err());
    }
    // An empty plaintext still seals to a nonce and a tag: the least the port
    // accepts.
    let empty = encrypt_value(&key, "").expect("encrypts");
    assert!(EncryptedSourceUrl::parse(empty).is_ok());
    assert_eq!(ENCRYPTED_URL_MIN_BYTES, 28);
}
