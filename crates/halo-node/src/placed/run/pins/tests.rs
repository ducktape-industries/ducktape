use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

#[derive(Default)]
struct Node {
    head: AtomicU64,
    pins: AtomicU64,
}

impl Node {
    fn at(head: u64) -> Arc<Node> {
        let node = Node::default();
        node.head.store(head, Ordering::SeqCst);
        Arc::new(node)
    }

    async fn pin(self: Arc<Node>) -> Result<u64, Refusal> {
        self.pins.fetch_add(1, Ordering::SeqCst);
        Ok(self.head.load(Ordering::SeqCst))
    }

    fn asked(&self) -> u64 {
        self.pins.load(Ordering::SeqCst)
    }
}

async fn step(pins: &Pins<u64>, node: &Arc<Node>, since: Since, heard: u64) -> u64 {
    let pin = || node.clone().pin();
    let pinned = pins.pinned(since, Some(heard), |_| true, pin).await;
    *pinned.unwrap()
}

#[tokio::test]
async fn the_steps_between_two_heads_ask_the_node_for_one_pin() {
    let (pins, node) = (Pins::default(), Node::at(7));
    for _ in 0..3 {
        assert_eq!(step(&pins, &node, Since::Heard, 7).await, 7);
    }
    assert_eq!(node.asked(), 1);
    node.head.store(8, Ordering::SeqCst);
    assert_eq!(step(&pins, &node, Since::Heard, 8).await, 8);
    assert_eq!(node.asked(), 2);
}

#[tokio::test]
async fn sending_pieces_shares_the_pin_but_a_read_sees_the_block_the_peer_wrote_about() {
    use super::super::{LaneAsk, since_lane};

    let (pins, node) = (Pins::default(), Node::at(7));
    assert_eq!(step(&pins, &node, Since::Heard, 7).await, 7);
    node.head.store(8, Ordering::SeqCst);
    let stream = 1;
    let bytes = b"piece".to_vec();
    let feed = b"answer".to_vec();
    for ask in [
        LaneAsk::Write {
            stream,
            bytes: bytes.clone(),
        },
        LaneAsk::Say { feed, bytes },
        LaneAsk::Finish { stream },
    ] {
        assert_eq!(step(&pins, &node, since_lane(&ask), 7).await, 7);
    }
    assert_eq!(node.asked(), 1);
    let read = LaneAsk::Read { stream };
    assert_eq!(step(&pins, &node, since_lane(&read), 7).await, 8);
    assert_eq!(node.asked(), 2);
}

#[tokio::test]
async fn a_run_a_lock_let_in_reads_the_write_landed_under_it_before_the_halo_hears_its_block() {
    let (pins, node) = (Pins::default(), Node::at(7));
    let lock = tokio::sync::Mutex::new(());
    let landing = async {
        let _taken = lock.lock().await;
        assert_eq!(step(&pins, &node, Since::Heard, 7).await, 7);
        node.head.store(8, Ordering::SeqCst);
        assert_eq!(step(&pins, &node, Since::Now, 7).await, 8);
    };
    let waiting = async {
        let _taken = lock.lock().await;
        step(&pins, &node, Since::Heard, 7).await
    };
    let ((), read_at) = tokio::join!(landing, waiting);
    assert_eq!(read_at, 8);
    assert_eq!(node.asked(), 2);
}

#[tokio::test]
async fn a_run_reads_on_at_the_pin_answered_while_another_waits_for_a_newer_one() {
    let (pins, node) = (Pins::default(), Node::at(7));
    step(&pins, &node, Since::Heard, 7).await;
    let (answer, answered) = tokio::sync::oneshot::channel::<u64>();
    let pin = || async move { Ok(answered.await.unwrap()) };
    let mut newer = pins.pinned(Since::Now, Some(7), |_| true, pin);
    assert!(futures::poll!(&mut newer).is_pending());
    for since in [Since::Heard, Since::Block(7)] {
        let read_at = step(&pins, &node, since, 7).now_or_never();
        assert_eq!(read_at, Some(7));
    }
    answer.send(8).unwrap();
    assert_eq!(*newer.await.unwrap(), 8);
    let read_at = step(&pins, &node, Since::Heard, 7).now_or_never();
    assert_eq!(read_at, Some(8));
    assert_eq!(node.asked(), 1);
}

#[tokio::test]
async fn the_landings_of_a_block_the_halo_has_not_heard_yet_ask_for_one_pin() {
    let (pins, node) = (Pins::default(), Node::at(7));
    step(&pins, &node, Since::Heard, 7).await;
    node.head.store(8, Ordering::SeqCst);
    let landed = Since::Block(8);
    for _ in 0..3 {
        let pin = || node.clone().pin();
        let read_at = pins.pinned(landed, Some(7), |at| *at >= landed.floor(), pin);
        assert_eq!(*read_at.await.unwrap(), 8);
    }
    assert_eq!(node.asked(), 2);
}

#[tokio::test]
async fn a_pin_that_does_not_serve_a_step_or_was_refused_is_asked_again() {
    let (pins, node) = (Pins::default(), Node::at(7));
    let refused = || async { Err::<u64, Refusal>(Refusal::new(reason::WRONG_STATE, "no pin")) };
    let asked = pins.pinned(Since::Heard, Some(7), |_| true, refused);
    assert!(asked.await.is_err());
    assert_eq!(step(&pins, &node, Since::Heard, 7).await, 7);
    node.head.store(8, Ordering::SeqCst);
    let pin = || node.clone().pin();
    let past_its_floor = pins.pinned(Since::Heard, Some(7), |at| *at >= 8, pin);
    assert_eq!(*past_its_floor.await.unwrap(), 8);
    assert_eq!(node.asked(), 2);
}

#[tokio::test]
async fn a_pin_ends_once_another_head_is_heard_and_no_step_reads_at_it() {
    let (pins, node) = (Pins::default(), Node::at(7));
    let pin = || node.clone().pin();
    let read_at = pins.pinned(Since::Heard, Some(7), |_| true, pin).await;
    let held = Arc::downgrade(&read_at.unwrap());
    pins.heard(Some(7));
    assert!(held.upgrade().is_some());
    pins.heard(Some(8));
    assert!(held.upgrade().is_none());
}

#[tokio::test]
async fn a_pin_the_node_let_go_is_given_to_no_later_step() {
    let (pins, node) = (Pins::default(), Node::at(7));
    step(&pins, &node, Since::Heard, 7).await;
    pins.let_go(|at| *at == 6);
    step(&pins, &node, Since::Heard, 7).await;
    assert_eq!(node.asked(), 1);
    pins.let_go(|at| *at == 7);
    step(&pins, &node, Since::Heard, 7).await;
    assert_eq!(node.asked(), 2);
}

#[tokio::test]
async fn a_step_that_stands_still_keeps_the_pin_it_asked_from_no_other() {
    let pins = Pins::default();
    let (answer, answered) = tokio::sync::oneshot::channel::<u64>();
    let pin = || async move { Ok(answered.await.unwrap()) };
    let mut standing_still = pins.pinned(Since::Heard, Some(7), |_| true, pin);
    assert!(futures::poll!(&mut standing_still).is_pending());
    let unasked = || async { Err::<u64, Refusal>(Refusal::new(reason::WRONG_STATE, "twice")) };
    let other = pins.pinned(Since::Heard, Some(7), |_| true, unasked);
    answer.send(7).unwrap();
    assert_eq!(*other.await.unwrap(), 7);
}

#[tokio::test]
async fn the_steps_that_ask_while_a_pin_is_on_its_way_share_the_one_asked_after_it() {
    let (pins, node) = (Pins::default(), Node::at(8));
    let (answer, answered) = tokio::sync::oneshot::channel::<u64>();
    let (sent, asked) = tokio::sync::oneshot::channel();
    let pin = || async move {
        sent.send(()).unwrap();
        Ok(answered.await.unwrap())
    };
    let on_its_way = pins.pinned(Since::Now, Some(7), |_| true, pin);
    asked.await.unwrap();
    let steps = [(); 3].map(|()| {
        let pin = || node.clone().pin();
        pins.pinned(Since::Now, Some(7), |_| true, pin)
    });
    answer.send(7).unwrap();
    for step in steps {
        assert_eq!(*step.await.unwrap(), 8);
    }
    assert_eq!(*on_its_way.await.unwrap(), 7);
    assert_eq!(node.asked(), 1);
}

#[test]
fn a_session_stands_until_the_heads_come_on_another_stream() {
    let standing = Standing::default();
    let opened = AtomicU64::new(0);
    let open = || {
        opened.fetch_add(1, Ordering::SeqCst);
        Client::new("http://unasked").sessioned()
    };
    for stream in [1, 1, 2, 2] {
        standing.under(stream, open);
    }
    assert_eq!(opened.into_inner(), 2);
}
