use abi::{BlobId, HostOp};

#[test]
fn holding_an_existing_blob_appends_a_host_op_without_upload_bytes() {
    let id = BlobId::Sha256([5; 32]);
    let line = b"file/chunk".to_vec();
    let op = HostOp::BlobHold {
        id,
        line: line.clone(),
    };
    let expected = [vec![27], abi::encode(&id), abi::encode(&line)].concat();
    assert_eq!(abi::encode(&op), expected);
    assert_eq!(abi::decode::<HostOp>(&expected).unwrap(), op);
    assert_eq!(op.as_put(), None);
}
