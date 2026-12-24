use abi::stowed::Unstowed;
use abi::{BlobId, HostOp};

#[test]
fn stowing_appends_host_ops_after_carry() {
    let id = BlobId::Sha256([5; 32]);
    let named = abi::encode(&id);
    let stow = HostOp::BlobStow {
        blobs: vec![Unstowed {
            id,
            kind: "a".into(),
            len: 2,
        }],
    };
    let cases = [
        (
            HostOp::BlobUnread { kind: "a".into() },
            vec![30, 1, 0, 0, 0, b'a'],
        ),
        (HostOp::BlobStowed(id), [vec![31], named.clone()].concat()),
        (
            stow,
            [
                vec![32, 1, 0, 0, 0],
                named,
                vec![1, 0, 0, 0, b'a'],
                vec![2, 0, 0, 0, 0, 0, 0, 0],
            ]
            .concat(),
        ),
        (HostOp::BlobStowage, vec![33]),
        (HostOp::BlobReaders, vec![34]),
    ];
    for (op, expected) in cases {
        assert_eq!(abi::encode(&op), expected);
        assert_eq!(abi::decode::<HostOp>(&expected).unwrap(), op);
        assert_eq!(op.as_put(), None);
    }
}
