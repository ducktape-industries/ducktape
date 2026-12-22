use abi::chain::Tip;
use chain_frame::frame::{Frame, Signing as _};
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

fn head(height: u64) -> Option<node_client::wire::Head> {
    Some(node_client::wire::Head {
        height,
        id: [0; 32],
        time: height * 10,
    })
}

#[tokio::test]
async fn a_query_at_a_height_its_first_pin_reaches_reads_at_that_pin() {
    let (_told, mut newest) = tokio::sync::watch::channel(head(9));
    let pinning = super::reaching(&mut newest, 7, || async { Ok(9u64) }, |at: &u64| *at);
    assert_eq!(pinning.await.unwrap(), 9);
}

#[tokio::test]
async fn a_query_at_a_later_height_pins_again_at_each_head_until_a_pin_reaches_it() {
    let (told, mut newest) = tokio::sync::watch::channel(head(5));
    let pins = std::sync::atomic::AtomicUsize::new(0);
    let pin = || {
        let asked = pins.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move { Ok([5u64, 7][asked]) }
    };
    let mut reaching = Box::pin(super::reaching(&mut newest, 7, pin, |at: &u64| *at));
    assert!(futures::poll!(&mut reaching).is_pending());
    told.send_replace(head(7));
    assert_eq!(reaching.await.unwrap(), 7);
    assert_eq!(pins.into_inner(), 2);
}

#[tokio::test]
async fn a_query_at_a_height_no_pin_reaches_is_refused_once_heads_stop() {
    let (told, mut newest) = tokio::sync::watch::channel(head(5));
    let pinning = super::reaching(&mut newest, 7, || async { Ok(5u64) }, |at: &u64| *at);
    let mut reaching = Box::pin(pinning);
    assert!(futures::poll!(&mut reaching).is_pending());
    drop(told);
    let refused = reaching.await.unwrap_err();
    assert_eq!(refused.reason, abi::reason::WRONG_STATE);
}

#[tokio::test]
async fn a_verified_step_pins_a_close_at_or_past_the_head_it_pinned_past_its_floor() {
    let (told, mut newest) = tokio::sync::watch::channel(head(12));
    let closes = std::sync::atomic::AtomicUsize::new(0);
    let close = || {
        let asked = closes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move { Ok([10u64, 12][asked]) }
    };
    let at = |at: &u64| *at;
    let pinning = super::floored(&mut newest, 9, || async { Ok(12u64) }, Some(close), at);
    let mut pinning = Box::pin(pinning);
    assert!(futures::poll!(&mut pinning).is_pending());
    told.send_replace(head(13));
    assert_eq!(pinning.await.unwrap(), 12);
    assert_eq!(closes.into_inner(), 2);
}

type Unasked = std::future::Ready<Result<u64, abi::Refusal>>;

#[tokio::test]
async fn an_unverified_step_reads_at_the_head_it_pinned_past_its_floor() {
    let (_told, mut newest) = tokio::sync::watch::channel(head(12));
    let unasked: Option<fn() -> Unasked> = None;
    let at = |at: &u64| *at;
    let pinning = super::floored(&mut newest, 9, || async { Ok(12u64) }, unasked, at);
    assert_eq!(pinning.await.unwrap(), 12);
}

#[test]
fn an_id_renamed_away_is_asked_under_the_id_it_runs_under_now() {
    let renames = vec![
        ("files".to_owned(), "x/files".to_owned()),
        ("compute".to_owned(), "o/compute".to_owned()),
        ("files".to_owned(), "o/files".to_owned()),
    ];
    assert_eq!(
        super::now_of(renames.clone(), "files"),
        Some("o/files".to_owned())
    );
    assert_eq!(super::now_of(renames.clone(), "o/files"), None);
    assert_eq!(super::now_of(renames, "chat"), None);
}
