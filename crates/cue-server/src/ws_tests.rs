use super::*;

#[test]
fn accept_key_matches_rfc6455() {
    assert_eq!(
        accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
}

/// RFC 6455 §5.7: a masked "Hello" from a client.
const MASKED_HELLO: [u8; 11] = [
    0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58,
];

#[tokio::test]
async fn decodes_masked_client_frames() {
    let mut r = Reader::new(&MASKED_HELLO[..]);
    assert_eq!(r.next().await.unwrap(), Some(Message::Text("Hello".into())));
    assert_eq!(r.next().await.unwrap(), None, "clean end of stream");
}

#[test]
fn encodes_server_frames_unmasked() {
    assert_eq!(
        frame(OP_TEXT, b"Hello"),
        vec![0x81, 0x05, b'H', b'e', b'l', b'l', b'o']
    );
    let medium = frame(OP_BINARY, &[7u8; 300]);
    assert_eq!(&medium[..4], &[0x82, 126, 0x01, 0x2c]);
    let big = frame(OP_BINARY, &vec![0u8; 70_000]);
    assert_eq!(&big[..2], &[0x82, 127]);
    assert_eq!(u64::from_be_bytes(big[2..10].try_into().unwrap()), 70_000);
}

fn masked(op: u8, fin: bool, payload: &[u8]) -> Vec<u8> {
    let key = [1u8, 2, 3, 4];
    let mut f = vec![if fin { 0x80 } else { 0 } | op];
    assert!(payload.len() < 126);
    f.push(0x80 | payload.len() as u8);
    f.extend_from_slice(&key);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
    f
}

#[tokio::test]
async fn reassembles_fragments_and_answers_control_frames() {
    let mut bytes = masked(OP_TEXT, false, b"Hel");
    bytes.extend(masked(OP_PING, true, b"p"));
    bytes.extend(masked(OP_CONT, true, b"lo"));
    bytes.extend(masked(OP_CLOSE, true, b""));
    let mut r = Reader::new(&bytes[..]);
    assert_eq!(r.next().await.unwrap(), Some(Message::Ping(b"p".to_vec())));
    assert_eq!(r.next().await.unwrap(), Some(Message::Text("Hello".into())));
    assert_eq!(r.next().await.unwrap(), Some(Message::Close));
}

#[tokio::test]
async fn rejects_unmasked_and_oversized_frames() {
    let unmasked = frame(OP_TEXT, b"hi");
    assert!(
        Reader::new(&unmasked[..]).next().await.is_err(),
        "clients must mask"
    );
    let mut huge = vec![0x82, 0xFF];
    huge.extend_from_slice(&(10u64 * 1024 * 1024).to_be_bytes());
    huge.extend_from_slice(&[0, 0, 0, 0]);
    assert!(
        Reader::new(&huge[..]).next().await.is_err(),
        "over the size limit"
    );
    let bad_utf8 = masked(OP_TEXT, true, &[0xff, 0xfe]);
    assert!(Reader::new(&bad_utf8[..]).next().await.is_err());
}
