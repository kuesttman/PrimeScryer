use super::*;

#[test]
fn round_trip_requires_exactly_the_original_sequence_and_a_complete_end() {
    // Test framing separately from the vault implementation's AEAD tests.
    struct Echo;
    impl FileKey for Echo {
        fn seal(&self, aad: &[u8], bytes: &[u8]) -> Option<Vec<u8>> {
            Some([aad, bytes].concat())
        }
        fn open(&self, aad: &[u8], bytes: &[u8]) -> Option<Vec<u8>> {
            bytes.strip_prefix(aad).map(<[u8]>::to_vec)
        }
    }
    let mut wire = Vec::new();
    let file = FileIdentity::new(None);
    let mut out = Blocks::new(&mut wire, &Echo, &file);
    out.emit(b"one").unwrap();
    let split = out.io.len();
    out.emit(b"two").unwrap();
    let end = out.io.len();
    out.emit(b"").unwrap();
    let read = |bytes: &[u8]| {
        let mut value = Vec::new();
        Blocks::new(bytes, &Echo, &file)
            .read_to_end(&mut value)
            .map(|_| value)
    };
    assert_eq!(read(&wire).unwrap(), b"onetwo");
    let (a, b, c) = (&wire[..split], &wire[split..end], &wire[end..]);
    for broken in [
        [b, a, c].concat(),
        [a, a, c].concat(),
        [a, b].concat(),
        [a, b, c, c].concat(),
        wire[..wire.len() - 1].to_vec(),
    ] {
        assert!(read(&broken).is_err());
    }
}
