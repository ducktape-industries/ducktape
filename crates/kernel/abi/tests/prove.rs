use abi::prove::{CertificateKind, Header, StateProof};

fn proof() -> StateProof {
    StateProof {
        location: 3,
        proof: vec![4],
    }
}

#[test]
fn a_certificate_kind_the_abi_does_not_name_fails_at_its_own_byte() {
    assert_eq!(abi::encode(&CertificateKind::Ed25519SimplexFinalize), [0]);
    let unknown = borsh::from_slice::<CertificateKind>(&[1]).unwrap_err();
    assert_eq!(unknown.kind(), std::io::ErrorKind::InvalidData);
    let header = Header {
        kind: CertificateKind::Ed25519SimplexFinalize,
        block: vec![1],
        certificate: vec![2],
        roots: Vec::new(),
        roots_proof: Vec::new(),
        validators: Vec::new(),
        validators_proof: proof(),
    };
    let mut bytes = abi::encode(&header);
    assert_eq!(bytes[0], 0);
    bytes[0] = 1;
    let refused = borsh::from_slice::<Header>(&bytes).unwrap_err();
    assert_eq!(refused.to_string(), unknown.to_string());
    let alone = borsh::from_slice::<Header>(&[1]).unwrap_err();
    assert_eq!(alone.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(alone.to_string(), unknown.to_string());
    assert!(abi::decode::<Header>(&bytes).is_err());
}

#[test]
fn a_varint_counts_seven_bits_a_byte() {
    let widths =
        [0, 1, 127, 128, 16_383, 16_384, 1 << 24, 1 << 62, u64::MAX].map(abi::chain::varint_len);
    assert_eq!(widths, [1, 1, 1, 2, 2, 3, 4, 9, 10]);
}
