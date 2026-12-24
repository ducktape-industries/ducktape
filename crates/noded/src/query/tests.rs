use super::*;

use std::sync::Arc;

use abi::carrier::{self, valset};
use commonware_cryptography::Signer as _;
use fixture_probe::{Reply, Step};
use node::{Frame, Signing as _};

use crate::turns::tests::{Flood, stranger};
use crate::view::tests::{Founded, NETWORK, TIME, founded};
use crate::view::{Speculative, View};

struct Nothing;

impl crate::placing::Gives for Nothing {
    async fn stored(&self, _: abi::BlobId) -> std::result::Result<Option<Vec<u8>>, Refusal> {
        Ok(None)
    }
}

fn pinned_at<'a, E: Context>(
    current: &'a Current<E>,
    finalized: &'a watch::Receiver<u64>,
    view: Arc<View<E>>,
) -> At<'a, E> {
    let chain = Chain {
        current,
        tips: finalized.clone(),
        finalized,
    };
    At::Pinned { chain, view }
}

fn chain<'a, E: Context>(
    current: &'a Current<E>,
    tips: watch::Receiver<u64>,
    finalized: &'a watch::Receiver<u64>,
) -> Chain<'a, E> {
    Chain {
        current,
        tips,
        finalized,
    }
}

fn verified(frame: Frame) -> VerifiedAsk {
    VerifiedAsk::Signed(node::verify_query(&frame.encode(), NETWORK).unwrap())
}

fn query_at(founded: &Founded, anchor: host::Tip) -> VerifiedAsk {
    verified(Frame::sign_query(
        &founded.key,
        NETWORK,
        anchor,
        "probe",
        abi::encode(&vec![Step::Env]),
    ))
}

#[test]
fn a_query_anchored_at_the_newest_tip_is_answered_over_a_layer_a_block_behind() {
    founded(|founded| async move {
        let asked = abi::encode(&carrier::Read::Valset(valset::Read::QueryPolicy));
        let anchor = founded.next.tip();
        let frame = Frame::sign_query(&founded.key, NETWORK, anchor, carrier::PROGRAM, asked);
        let current = Current::new();
        current.views.store(Some(founded.next.clone()));
        current.speculative.store(Some(Arc::new(Speculative::over(
            founded.first.clone(),
            founded.first.snapshot(),
            1,
        ))));
        let (_tips, tipped) = watch::channel(anchor.height);
        let (_finalized, known) = watch::channel(anchor.height);
        let (chain, layer) = (chain(&current, tipped, &known), Layer::Preconfirmed);
        let (_, queried) = answer(&Nothing, chain, layer, verified(frame), &stranger(), || {
            TIME
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            abi::decode::<carrier::Answer>(&queried.answer.unwrap()).unwrap(),
            carrier::Answer::Valset(valset::Answer::QueryPolicy(QueryPolicy::Signed))
        );
    });
}

#[cfg(feature = "testkit")]
#[test]
fn a_signed_query_waits_for_its_finalized_anchor_and_reads_the_view_published_after_the_wait() {
    founded(|founded| async move {
        let anchor = founded.next.tip();
        let query = query_at(&founded, anchor);
        let current = Current::new();
        current.views.store(Some(founded.first.clone()));
        let (tips, tipped) = watch::channel(founded.first.tip().height);
        let (_finalized, known) = watch::channel(anchor.height);
        let mut checking = current.checking_anchors.arm();
        let asker = stranger();
        let mut answered = std::pin::pin!(answer(
            &Nothing,
            chain(&current, tipped, &known),
            Layer::Confirmed,
            query,
            &asker,
            || TIME,
        ));
        let waiting = tokio::select! {
            waiting = checking.recv() => waiting.unwrap(),
            early = &mut answered => match early {
                Ok(Err(refusal)) => panic!("the query refused an unapplied anchor: {}", refusal.reason),
                Ok(Ok(_)) => panic!("the query answered before its anchor was applied"),
                Err(error) => panic!("the query failed before its anchor was applied: {error}"),
            },
        };
        assert_eq!(waiting.height, anchor.height);
        current.views.store(Some(founded.next.clone()));
        tips.send_replace(anchor.height);
        waiting.release();
        let (_, queried) = answered.await.unwrap().unwrap();
        let replies: Vec<Reply> = abi::decode(&queried.answer.unwrap()).unwrap();
        let [Reply::Env(env)] = replies.as_slice() else {
            panic!("the query answers its environment: {replies:?}");
        };
        assert_eq!(env.height, anchor.height);
        assert_eq!(
            env.origin,
            Origin::External(founded.key.public_key().as_ref().to_vec())
        );
    });
}

#[test]
fn a_signed_query_anchored_beyond_known_finalization_is_refused_without_waiting() {
    founded(|founded| async move {
        let query = query_at(&founded, founded.next.tip());
        let current = Current::new();
        current.views.store(Some(founded.first.clone()));
        let (_tips, tipped) = watch::channel(founded.first.tip().height);
        let (_finalized, known) = watch::channel(founded.first.tip().height);
        let (chain, layer) = (chain(&current, tipped, &known), Layer::Confirmed);
        let refused = answer(&Nothing, chain, layer, query, &stranger(), || TIME)
            .await
            .unwrap();
        let Err(refused) = refused else {
            panic!("the query accepted an anchor beyond finalization");
        };
        assert_eq!(refused.reason, reason::ANCHOR);
    });
}

#[test]
fn a_signed_query_with_the_wrong_id_for_a_finalized_anchor_is_refused_after_the_block_is_applied() {
    founded(|founded| async move {
        let mut anchor = founded.next.tip();
        anchor.id[0] ^= 1;
        let query = query_at(&founded, anchor);
        let current = Current::new();
        current.views.store(Some(founded.next.clone()));
        let (_tips, tipped) = watch::channel(anchor.height);
        let (_finalized, known) = watch::channel(anchor.height);
        let (chain, layer) = (chain(&current, tipped, &known), Layer::Confirmed);
        let refused = answer(&Nothing, chain, layer, query, &stranger(), || TIME)
            .await
            .unwrap();
        let Err(refused) = refused else {
            panic!("the query accepted a different block id");
        };
        assert_eq!(refused.reason, reason::ANCHOR);
    });
}

#[test]
fn a_signed_query_wait_ends_when_the_applied_tip_stream_closes() {
    founded(|founded| async move {
        let query = query_at(&founded, founded.next.tip());
        let current = Current::new();
        current.views.store(Some(founded.first.clone()));
        let (tips, tipped) = watch::channel(founded.first.tip().height);
        let (_finalized, known) = watch::channel(founded.next.tip().height);
        drop(tips);
        let (chain, layer) = (chain(&current, tipped, &known), Layer::Confirmed);
        let answered = answer(&Nothing, chain, layer, query, &stranger(), || TIME).await;
        assert!(matches!(answered, Err(crate::Error::Stopped)));
    });
}

#[test]
fn an_unsigned_query_reads_as_no_key_and_is_answered_only_while_the_network_opens_them() {
    let Ok(asking) = unsigned_asking(QueryPolicy::Open, "probe".into(), vec![1]) else {
        panic!("an open network answers it");
    };
    assert!(asking.reader.is_empty(), "it reads as no key");
    assert_eq!(asking.target, "probe");
    assert_eq!(asking.payload, [1]);
    let Err(refused) = unsigned_asking(QueryPolicy::Signed, "probe".into(), vec![1]) else {
        panic!("a network that answers only signed queries refuses it");
    };
    assert_eq!(refused.reason, reason::UNAUTHORIZED);
}

#[test]
fn a_pinned_read_reads_the_view_its_pin_holds_and_is_judged_at_the_newest_one() {
    founded(|founded| async move {
        let current = Current::new();
        current.views.store(Some(founded.next.clone()));
        let (_finalized, known) = watch::channel(founded.next.tip().height);
        let asking = VerifiedAsk::Unsigned {
            target: "probe".into(),
            payload: Vec::new(),
        };
        let at = pinned_at(&current, &known, founded.first.clone());
        let (judging, reading) = viewed(at, &asking, Layer::Confirmed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(judging.tip(), founded.next.tip());
        assert_eq!(reading.height(), founded.first.tip().height);
        let at = pinned_at(&current, &known, founded.first.clone());
        let preconfirmed = viewed(at, &asking, Layer::Preconfirmed).await.unwrap();
        let Err(refused) = preconfirmed else {
            panic!("a pinned read of the preconfirmed layer is refused");
        };
        assert_eq!(refused.reason, reason::INVALID_INPUT);
    });
}

#[test]
fn a_pinned_scan_signed_at_a_tip_newer_than_its_pin_is_fresh_and_reads_its_pin() {
    founded(|founded| async move {
        let current = Current::new();
        current.views.store(Some(founded.next.clone()));
        let anchor = founded.next.tip();
        assert!(anchor.height > founded.first.tip().height);
        let frame = Frame::sign_query(
            &founded.key,
            NETWORK,
            anchor,
            "probe",
            abi::encode(&Scan::prefix(b"")),
        );
        let (_finalized, known) = watch::channel(anchor.height);
        let pinned = pinned_at(&current, &known, founded.first.clone());
        let scanned = scan(
            pinned,
            Layer::Confirmed,
            verified(frame),
            &stranger(),
            || TIME,
        )
        .await
        .unwrap();
        if let Err(refused) = scanned {
            panic!(
                "a pin older than its reader's anchor is refused: {}",
                refused.sentence
            );
        }
    });
}

#[test]
fn a_query_with_a_standing_is_answered_while_a_flood_of_strangers_fills_the_room() {
    founded(|founded| async move {
        let current = Current::new();
        current.views.store(Some(founded.next.clone()));
        let anchor = founded.next.tip();
        let (_tips, tipped) = watch::channel(anchor.height);
        let (_finalized, known) = watch::channel(anchor.height);
        let mut flood = Flood::filling();
        let asked = |asker: Asker| {
            let chain = chain(&current, tipped.clone(), &known);
            let query = query_at(&founded, anchor);
            async move { answer(&Nothing, chain, Layer::Confirmed, query, &asker, || TIME).await }
        };
        let refused = asked(flood.stranger()).await;
        assert!(matches!(refused, Err(crate::Error::Full)));
        let (_, queried) = asked(flood.account(7)).await.unwrap().unwrap();
        let replies: Vec<Reply> = abi::decode(&queried.answer.unwrap()).unwrap();
        assert!(matches!(replies.as_slice(), [Reply::Env(_)]));
        flood.over().await;
        asked(flood.stranger()).await.unwrap().unwrap();
    });
}

#[test]
fn a_pin_holds_its_view_until_its_reader_lets_it_go() {
    use crate::view::Held;
    founded(|founded| async move {
        let current = Current::new();
        current.views.store(Some(founded.next.clone()));
        let pinning = current.pins.pin(7, Held::Head(founded.first.clone()));
        let held = current.pins.view(7).expect("a held pin answers its view");
        assert_eq!(held.tip(), founded.first.tip());
        let Err(headed) = current.pins.close(7) else {
            panic!("a head's pin proves no close");
        };
        assert_eq!(headed.reason, abi::reason::INVALID_INPUT);
        drop(pinning);
        let Err(let_go) = current.pins.view(7) else {
            panic!("a pin let go holds no view");
        };
        assert_eq!(let_go.reason, abi::reason::STALE, "its reader pins again");
    });
}

#[test]
fn withdrawing_the_nodes_views_ends_every_held_pin() {
    use crate::view::Held;
    use futures::StreamExt as _;
    founded(|founded| async move {
        let current = Current::new();
        current.views.store(Some(founded.next.clone()));
        let pinning = current.pins.pin(7, Held::Head(founded.first.clone()));
        let mut held = Box::pin(pinning.held());
        assert!(futures::poll!(held.next()).is_pending());
        current.withdraw();
        assert!(
            held.next().await.is_none(),
            "a withdrawn node ends its pins"
        );
        assert!(current.pins.view(7).is_err());
    });
}
