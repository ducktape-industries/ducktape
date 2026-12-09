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

fn blob(body: &[u8]) -> Option<abi::Blob> {
    Some(abi::Blob {
        kind: "chunk".into(),
        body: body.to_vec(),
    })
}

#[test]
fn a_query_stats_a_blob_as_its_kind_and_body_length() {
    let header = super::header(blob(b"sealed chunk"));
    let header = header.expect("a held blob has a header");
    assert_eq!((header.kind.as_str(), header.len), ("chunk", 12));
    assert_eq!(super::header(None), None);
}

#[test]
fn a_query_reads_a_blobs_slice_cut_at_its_end() {
    let read = |offset, len| super::sliced(blob(b"0123456789"), offset, len);
    assert_eq!(read(2, 3).as_deref(), Some(&b"234"[..]));
    assert_eq!(read(8, 64).as_deref(), Some(&b"89"[..]));
    assert_eq!(read(12, 4).as_deref(), Some(&b""[..]));
    assert_eq!(read(0, u64::MAX).as_deref(), Some(&b"0123456789"[..]));
    assert_eq!(super::sliced(None, 0, 4), None);
}

fn env(height: u64) -> abi::Env {
    abi::Env {
        network: b"network".to_vec(),
        height,
        time: height * 10,
        me: "secrets".into(),
        origin: abi::Origin::System,
        sender: None,
        roles: abi::Roles::default(),
        cause: abi::Cause::Direct,
    }
}

fn head(height: u64) -> Option<node_client::wire::Head> {
    Some(node_client::wire::Head {
        height,
        id: [0; 32],
        time: height * 10,
    })
}

#[tokio::test]
async fn a_query_at_a_height_the_run_reached_reads_at_the_runs_head() {
    let (_told, mut newest) = tokio::sync::watch::channel(None);
    let at = super::reached(&mut newest, &env(9), 7).await.unwrap();
    assert_eq!(at, env(9));
}

#[tokio::test]
async fn a_query_at_a_later_height_reads_at_the_first_head_reaching_it() {
    let (told, mut newest) = tokio::sync::watch::channel(head(6));
    let reached = tokio::spawn(async move { super::reached(&mut newest, &env(5), 7).await });
    told.send(head(7)).unwrap();
    let at = reached.await.unwrap().unwrap();
    assert_eq!((at.height, at.time, at.me.as_str()), (7, 70, "secrets"));
}

#[tokio::test]
async fn a_query_at_a_height_no_head_reaches_is_refused_once_heads_stop() {
    let (told, mut newest) = tokio::sync::watch::channel(head(6));
    drop(told);
    let refused = super::reached(&mut newest, &env(5), 7).await.unwrap_err();
    assert_eq!(refused.reason, abi::reason::WRONG_STATE);
}
