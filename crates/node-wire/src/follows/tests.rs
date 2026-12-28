use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Wake;

use abi::{Root, reason};

use super::*;
use crate::SESSION_MESSAGE_BYTES;

#[derive(Default)]
struct Woken(AtomicUsize);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn polled<T>(poll: impl FnOnce(&mut Context<'_>) -> Poll<T>) -> Option<T> {
    match poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(ready) => Some(ready),
        Poll::Pending => None,
    }
}

fn asks(follows: &Follows) -> Vec<SessionAsk> {
    std::iter::from_fn(|| polled(|cx| follows.poll_ask(cx)).flatten())
        .map(|ask| abi::decode(&ask).unwrap())
        .collect()
}

fn tell(follows: &Follows, id: u64, told: Told) {
    follows.heard(&abi::encode(&SessionTold { id, told }));
}

fn push(follows: &Follows, id: u64, pushed: &Pushed) {
    tell(follows, id, Told::Body(abi::encode(pushed)));
}

fn stands(follows: &Follows, program: &str) -> Following {
    let following = follows.follow(None, Follow::keys(program)).unwrap();
    tell(follows, following.0.id, Told::Status(200));
    following
}

fn head(height: u64) -> Head {
    Head {
        height,
        id: [0; 32],
        time: height,
    }
}

fn wrote(height: u64, keys: &[&str], answers: &[(u32, Outcome)]) -> Pushed {
    Pushed::Block {
        height,
        root: Root([height as u8; 32]),
        writes: (keys.iter().map(|key| (key.as_bytes().to_vec(), None))).collect(),
        answers: answers.to_vec(),
    }
}

fn next(following: &mut Following) -> Option<Option<Result<Pushed, Ended>>> {
    polled(|cx| following.poll_next(cx))
}

fn newest(heads: &mut Heads) -> Option<Option<Result<Head, Ended>>> {
    polled(|cx| heads.poll_next(cx))
}

#[test]
fn many_follows_ask_the_heads_once_and_a_quiet_block_is_one_message_that_wakes_no_follow() {
    let follows = Follows::default();
    let mut heads = follows.heads().unwrap();
    let mut other = follows.heads().unwrap();
    let mut following: Vec<Following> = (0..12)
        .map(|n| stands(&follows, &format!("p{n}")))
        .collect();
    let asked = asks(&follows);
    let of_heads = |ask: &&SessionAsk| ask.asked == SessionAsked::Heads;
    assert_eq!(asked.iter().filter(of_heads).count(), 1);
    assert_eq!(asked.len(), 13);
    let woken = Arc::new(Woken::default());
    let waker = Waker::from(woken.clone());
    for follow in &mut following {
        let mut cx = Context::from_waker(&waker);
        assert!(follow.poll_next(&mut cx).is_pending());
    }
    for height in 1..=50 {
        tell(
            &follows,
            asked[0].id,
            Told::Body(abi::encode(&head(height))),
        );
        assert_eq!(newest(&mut heads), Some(Some(Ok(head(height)))));
    }
    assert_eq!(woken.0.load(Ordering::SeqCst), 0);
    assert_eq!(newest(&mut other), Some(Some(Ok(head(50)))));
    assert_eq!(
        newest(&mut other),
        None,
        "a slow reader takes the newest alone"
    );
    let mut later = follows.heads().unwrap();
    assert_eq!(newest(&mut later), Some(Some(Ok(head(50)))));
    assert!(
        asks(&follows).is_empty(),
        "nothing more is asked of the node"
    );
}

#[test]
fn a_reader_that_falls_behind_is_owed_one_message_and_holds_back_no_other() {
    let follows = Follows::default();
    let mut slow = stands(&follows, "slow");
    let mut quick = stands(&follows, "quick");
    let moved = |to: &str| Outcome::Answered(to.as_bytes().to_vec());
    for height in 1..=1_000 {
        let key = ["a", "b"][height as usize % 2];
        let answer = (7, moved(&height.to_string()));
        push(&follows, slow.0.id, &wrote(height, &[key], &[answer]));
        push(&follows, quick.0.id, &wrote(height, &["c"], &[]));
        let heard = next(&mut quick);
        assert_eq!(heard, Some(Some(Ok(wrote(height, &["c"], &[])))));
    }
    let all = wrote(1_000, &["a", "b"], &[(7, moved("1000"))]);
    assert_eq!(next(&mut slow), Some(Some(Ok(all))));
    assert_eq!(next(&mut slow), None);
}

#[test]
fn a_seed_is_owed_whole_before_the_writes_after_it() {
    let follows = Follows::default();
    let mut following = stands(&follows, "p");
    let page = |key: u8| Pushed::Seed {
        height: 3,
        entries: vec![(vec![key], vec![key])],
    };
    push(&follows, following.0.id, &page(1));
    push(&follows, following.0.id, &page(2));
    push(&follows, following.0.id, &Pushed::Seeded { height: 3 });
    push(&follows, following.0.id, &wrote(4, &["a"], &[]));
    push(&follows, following.0.id, &wrote(5, &["b"], &[]));
    let whole = Pushed::Seed {
        height: 3,
        entries: vec![(vec![1], vec![1]), (vec![2], vec![2])],
    };
    let owed = [
        whole,
        Pushed::Seeded { height: 3 },
        wrote(5, &["a", "b"], &[]),
    ];
    for pushed in owed {
        assert_eq!(next(&mut following), Some(Some(Ok(pushed))));
    }
    assert_eq!(next(&mut following), None);
}

#[test]
fn a_block_and_the_frames_predicted_over_it_are_owed_as_the_block() {
    let follows = Follows::default();
    let mut following = stands(&follows, "p");
    let flushed = |height: u64, key: &str| Pushed::Flushed {
        height,
        writes: vec![(key.as_bytes().to_vec(), None)],
        answers: Vec::new(),
    };
    push(&follows, following.0.id, &flushed(1, "a"));
    push(&follows, following.0.id, &flushed(1, "b"));
    let both = Pushed::Flushed {
        height: 1,
        writes: vec![(b"a".to_vec(), None), (b"b".to_vec(), None)],
        answers: Vec::new(),
    };
    assert_eq!(next(&mut following), Some(Some(Ok(both))));
    push(&follows, following.0.id, &flushed(1, "a"));
    push(&follows, following.0.id, &wrote(2, &["b"], &[]));
    push(&follows, following.0.id, &flushed(2, "c"));
    let block = wrote(2, &["a", "b", "c"], &[]);
    assert_eq!(next(&mut following), Some(Some(Ok(block))));
}

#[test]
fn a_lost_session_ends_everything_read_on_it_at_once_and_takes_no_more_asks() {
    let follows = Follows::default();
    let mut heads = follows.heads().unwrap();
    let mut following: Vec<Following> =
        (0..3).map(|n| stands(&follows, &format!("p{n}"))).collect();
    push(&follows, following[0].0.id, &wrote(1, &["a"], &[]));
    follows.lost("the node stopped");
    let lost = || Some(Some(Err(Ended::Lost("the node stopped".to_owned()))));
    assert_eq!(
        next(&mut following[0]),
        Some(Some(Ok(wrote(1, &["a"], &[]))))
    );
    for follow in &mut following {
        assert_eq!(next(follow), lost());
        assert_eq!(next(follow), Some(None));
    }
    assert_eq!(
        newest(&mut heads).map(|head| head.map(|head| head.is_err())),
        Some(Some(true))
    );
    assert_eq!(polled(|cx| follows.poll_ask(cx)), Some(None));
    assert!(follows.heads().is_none());
    assert!(follows.follow(None, Follow::keys("p")).is_none());
    assert!(!following[1].watching().send(Watch::Drop { id: 1 }));
}

#[test]
fn a_follow_the_node_refuses_or_ends_leaves_the_others_standing() {
    let follows = Follows::default();
    let refused = follows.follow(None, Follow::keys("closed")).unwrap();
    let mut cut = stands(&follows, "cut");
    let mut other = stands(&follows, "other");
    tell(&follows, refused.0.id, Told::Status(400));
    tell(&follows, refused.0.id, Told::Body(vec![1]));
    tell(&follows, refused.0.id, Told::Body(vec![2]));
    tell(&follows, refused.0.id, Told::Ended);
    tell(&follows, cut.0.id, Told::Cut("no longer read".to_owned()));
    let opened = |following: &Following| {
        let mut opening = Box::pin(following.opened());
        polled(|cx| std::future::Future::poll(opening.as_mut(), cx))
    };
    let why = Ended::Refused {
        status: 400,
        body: vec![1, 2],
    };
    assert_eq!(opened(&refused), Some(Err(why)));
    assert_eq!(opened(&other), Some(Ok(())));
    let ended = Ended::Cut("no longer read".to_owned());
    assert_eq!(next(&mut cut), Some(Some(Err(ended))));
    push(&follows, other.0.id, &wrote(1, &["a"], &[]));
    assert_eq!(next(&mut other), Some(Some(Ok(wrote(1, &["a"], &[])))));
}

fn call(body: Vec<u8>) -> LaneCall {
    LaneCall {
        node: vec![7; 32],
        lane: "answers/live".to_owned(),
        meta: Vec::new(),
        body,
    }
}

fn heard(listening: &mut Listening) -> Option<Option<Result<Vec<u8>, Ended>>> {
    polled(|cx| listening.poll_next(cx))
}

#[test]
fn a_lane_is_heard_byte_for_byte_beside_the_follows_until_its_far_end_finished() {
    let follows = Follows::default();
    let mut other = stands(&follows, "other");
    asks(&follows);
    let mut listening = follows.listen(None, call(b"ask".to_vec())).unwrap();
    let id = listening.0.id;
    let asked: Vec<SessionAsked> = asks(&follows).into_iter().map(|ask| ask.asked).collect();
    assert_eq!(asked, [SessionAsked::Lane(call(b"ask".to_vec()))]);
    tell(&follows, id, Told::Status(200));
    assert_eq!(heard(&mut listening), None);
    tell(&follows, id, Told::Body(b"one ".to_vec()));
    tell(&follows, id, Told::Body(b"two".to_vec()));
    push(&follows, other.0.id, &wrote(1, &["a"], &[]));
    tell(&follows, id, Told::Ended);
    assert_eq!(heard(&mut listening), Some(Some(Ok(b"one two".to_vec()))));
    assert_eq!(heard(&mut listening), Some(Some(Err(Ended::Finished))));
    assert_eq!(heard(&mut listening), Some(None));
    assert_eq!(next(&mut other), Some(Some(Ok(wrote(1, &["a"], &[])))));
}

#[test]
fn a_lane_asked_with_more_than_a_message_holds_is_refused_alone() {
    let follows = Follows::default();
    let _other = stands(&follows, "other");
    asks(&follows);
    let long = vec![0; SESSION_MESSAGE_BYTES];
    let mut refused = follows.listen(None, call(long)).unwrap();
    let Some(Some(Err(Ended::Refused { status, body }))) = heard(&mut refused) else {
        panic!("a lane asked with too much is refused as a node refuses it");
    };
    assert_eq!(status, 400);
    let refusal = abi::decode::<Refusal>(&body).unwrap();
    assert_eq!(refusal.reason, reason::CAPACITY);
}

#[test]
fn an_ask_no_session_takes_is_refused_to_its_own_reader_and_never_sent() {
    let follows = Follows::default();
    let mut other = stands(&follows, "other");
    let mut watched = stands(&follows, "watched");
    asks(&follows);
    let long = vec![0; SESSION_MESSAGE_BYTES];
    let watch = Watch::Ask {
        id: 1,
        frame: long.clone(),
    };
    assert!(watched.watching().send(watch));
    let answer = next(&mut watched);
    let Some(Some(Ok(Pushed::Answer { id: 1, outcome, .. }))) = answer else {
        panic!("a query too long to ask is answered on its follow");
    };
    let Outcome::Refused(refusal) = outcome else {
        panic!("a query too long to ask is refused");
    };
    assert_eq!(refusal.reason, reason::CAPACITY);
    let dropped = SessionAsked::Watch {
        follow: watched.0.id,
        watch: Watch::Drop { id: 1 },
    };
    let asked = |follows: &Follows| -> Vec<SessionAsked> {
        asks(follows).into_iter().map(|ask| ask.asked).collect()
    };
    assert_eq!(asked(&follows), [dropped]);
    let seeded = Follow::seeded("long", &[long]);
    let mut refused = follows.follow(None, seeded).unwrap();
    assert!(asked(&follows).is_empty());
    let Some(Some(Err(Ended::Refused { status, body }))) = next(&mut refused) else {
        panic!("a follow too long to ask is refused as a node refuses one");
    };
    assert_eq!(status, 400);
    let refusal = abi::decode::<Refusal>(&body).unwrap();
    assert_eq!(refusal.reason, reason::CAPACITY);
    assert_eq!(asked(&follows), [SessionAsked::Release(refused.0.id)]);
    for standing in [&mut watched, &mut other] {
        push(&follows, standing.0.id, &wrote(1, &["a"], &[]));
        assert_eq!(next(standing), Some(Some(Ok(wrote(1, &["a"], &[])))));
    }
}

#[test]
fn a_reader_that_leaves_lets_its_follow_go_and_the_last_one_ends_the_session() {
    let follows = Follows::default();
    let first = stands(&follows, "first");
    let second = stands(&follows, "second");
    asks(&follows);
    let (released, watching) = (first.0.id, first.watching());
    drop(first);
    assert!(!watching.send(Watch::Drop { id: 1 }));
    let asked: Vec<SessionAsked> = asks(&follows).into_iter().map(|ask| ask.asked).collect();
    assert_eq!(asked, [SessionAsked::Release(released)]);
    assert!(second.watching().send(Watch::Drop { id: 4 }));
    let watch = SessionAsked::Watch {
        follow: second.0.id,
        watch: Watch::Drop { id: 4 },
    };
    assert_eq!(asks(&follows)[0].asked, watch);
    drop(second);
    assert_eq!(polled(|cx| follows.poll_ask(cx)), Some(None));
    assert!(follows.follow(None, Follow::keys("p")).is_none());
}

#[test]
fn a_follow_names_its_own_socket_for_a_node_that_serves_none_on_a_session() {
    assert_eq!(Follow::keys("chat").socket(), "/v1/watch/chat?keys");
    let flushed = Follow {
        flushed: true,
        ..Follow::keys("a/chat")
    };
    assert_eq!(flushed.socket(), "/v1/watch/a/chat?keys&flushed");
    let seeded = Follow::seeded("halo", &[vec![1, 0xff], b"s".to_vec()]);
    let named = "/v1/watch/halo?seed&prefix=01ff&prefix=73";
    assert_eq!(seeded.socket(), named);
}
