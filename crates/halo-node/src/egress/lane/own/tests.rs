use abi::HashKind;

use super::*;

fn part(bytes: &[u8]) -> (BlobId, Vec<u8>) {
    let framed = blob::frame("part", bytes).unwrap();
    (blob::id_of(HashKind::Sha256, &framed).unwrap(), framed)
}

#[test]
fn a_body_is_its_parts_unframed() {
    let (first, first_framed) = part(b"{\"model\":");
    let (second, second_framed) = part(b"\"x\"}");
    let body = body_of(
        &[first, second],
        vec![Some(first_framed), Some(second_framed)],
    )
    .unwrap();
    assert_eq!(body, b"{\"model\":\"x\"}");
}

#[test]
fn a_part_not_held_yet_is_named_as_not_held() {
    let (first, first_framed) = part(b"a");
    let (second, _) = part(b"b");
    let error = body_of(&[first, second], vec![Some(first_framed), None]).unwrap_err();
    assert!(error.contains("does not hold part"), "{error}");
}
