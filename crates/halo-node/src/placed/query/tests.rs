use abi::chain::Tip;
use chain_frame::frame::Frame;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

#[test]
fn a_placement_asks_a_query_as_the_signer_of_the_frames_its_halo_signs() {
    let key = PrivateKey::from_seed(7);
    let anchor = Tip {
        height: 1,
        id: [0; 32],
    };
    let frame = Frame::sign(&key, b"network", anchor, None, "files", Vec::new());
    assert_eq!(super::asker(&key), abi::Origin::External(frame.body.signer));
}
