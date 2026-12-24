use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

use super::*;

type Told = node_client::Result<Head>;
type Answer = node_client::Result<UnboundedReceiver<Told>>;

/// What each member answers the asks for its heads, one after another; past them it refuses.
#[derive(Clone, Default)]
struct Nodes(Arc<Mutex<HashMap<PublicKey, VecDeque<Answer>>>>);

impl Nodes {
    fn answer(&self, member: &PublicKey, answer: Answer) {
        let mut answers = self.0.lock().unwrap();
        answers.entry(member.clone()).or_default().push_back(answer);
    }

    fn serves(&self, member: &PublicKey) -> UnboundedSender<Told> {
        let (telling, told) = unbounded();
        self.answer(member, Ok(told));
        telling
    }

    fn refuses(&self, member: &PublicKey) {
        self.answer(member, Err(node_client::Error::Closed));
    }

    fn asked(&self, member: &PublicKey) -> Answer {
        let mut answers = self.0.lock().unwrap();
        let next = answers.get_mut(member).and_then(VecDeque::pop_front);
        next.unwrap_or(Err(node_client::Error::Closed))
    }
}

struct Stage {
    nodes: Nodes,
    linking: watch::Sender<Vec<Way>>,
    refusing: mpsc::UnboundedSender<WayIn>,
    way_in: watch::Receiver<WayIn>,
    moves: watch::Receiver<u64>,
}

impl Stage {
    fn trusting(height: u64) -> Stage {
        let nodes = Nodes::default();
        let (linking, linked) = watch::channel(Vec::new());
        let (refusing, refused) = mpsc::unbounded_channel();
        let (choosing, way_in) = watch::channel(WayIn::Asking);
        let (moving, moves) = watch::channel(0);
        let asked = nodes.clone();
        let heads = move |member: PublicKey| {
            let answer = asked.asked(&member);
            async move { answer }
        };
        tokio::spawn(chosen(
            linked,
            refused,
            heads,
            move || height,
            choosing,
            Arc::new(moving),
        ));
        Stage {
            nodes,
            linking,
            refusing,
            way_in,
            moves,
        }
    }

    fn link(&self, ways: &[Way]) {
        self.linking.send_replace(ways.to_vec());
    }

    async fn comes_to(&mut self, expected: WayIn) {
        let came = self.way_in.wait_for(|now| *now == expected).await;
        assert!(came.is_ok());
    }
}

fn way(seed: u64, since_ms: u64) -> Way {
    Way {
        member: PrivateKey::from_seed(seed).public_key(),
        since_ms,
        ended: 0,
    }
}

fn tell(telling: &UnboundedSender<Told>, height: u64) {
    let head = Head {
        height,
        id: [0; 32],
        time: 0,
    };
    telling.unbounded_send(Ok(head)).unwrap();
}

#[tokio::test]
async fn a_member_whose_node_is_behind_is_passed_over_until_its_heads_reach_the_trusted_height() {
    let mut stage = Stage::trusting(100);
    let [behind, current] = [way(1, 1), way(2, 1)];
    let behind_tells = stage.nodes.serves(&behind.member);
    let current_tells = stage.nodes.serves(&current.member);
    tell(&behind_tells, 40);
    tell(&current_tells, 120);
    stage.link(&[behind.clone(), current.clone()]);
    stage.comes_to(WayIn::Through(Box::new(current))).await;
    tell(&behind_tells, 99);
    tell(&behind_tells, 100);
    stage.comes_to(WayIn::Through(Box::new(behind))).await;
    assert_eq!(
        *stage.moves.borrow(),
        2,
        "the way moved to the current member and then to the one that caught up, never before"
    );
}

#[tokio::test]
async fn with_every_linked_member_behind_the_halo_is_away_until_one_catches_up() {
    let mut stage = Stage::trusting(100);
    let only = way(1, 1);
    let tells = stage.nodes.serves(&only.member);
    tell(&tells, 40);
    stage.link(std::slice::from_ref(&only));
    stage.comes_to(WayIn::Away(Why::Behind)).await;
    assert_eq!(*stage.moves.borrow(), 0);
    tell(&tells, 100);
    stage.comes_to(WayIn::Through(Box::new(only))).await;
}

#[tokio::test]
async fn a_member_that_never_answers_keeps_no_other_from_being_gone_through() {
    let mut stage = Stage::trusting(100);
    let [silent, current] = [way(1, 1), way(2, 1)];
    let _says_nothing = stage.nodes.serves(&silent.member);
    let current_tells = stage.nodes.serves(&current.member);
    stage.link(&[silent, current.clone()]);
    tell(&current_tells, 100);
    stage.comes_to(WayIn::Through(Box::new(current))).await;
}

#[tokio::test]
async fn a_member_gone_through_whose_heads_end_is_asked_again_and_the_next_current_one_takes_over()
{
    let mut stage = Stage::trusting(100);
    let [first, next] = [way(1, 1), way(2, 1)];
    let first_tells = stage.nodes.serves(&first.member);
    let _asked_beside_it = stage.nodes.serves(&next.member);
    tell(&first_tells, 100);
    stage.link(&[first.clone(), next.clone()]);
    stage
        .comes_to(WayIn::Through(Box::new(first.clone())))
        .await;
    stage.nodes.refuses(&first.member);
    let next_tells = stage.nodes.serves(&next.member);
    tell(&next_tells, 101);
    drop(first_tells);
    stage.comes_to(WayIn::Through(Box::new(next))).await;
}

#[tokio::test]
async fn a_link_that_goes_leaves_no_way_in_and_one_that_opens_anew_is_asked_anew() {
    let mut stage = Stage::trusting(100);
    let before = way(1, 1);
    let tells = stage.nodes.serves(&before.member);
    tell(&tells, 100);
    stage.link(std::slice::from_ref(&before));
    stage.comes_to(WayIn::Through(Box::new(before))).await;
    stage.link(&[]);
    stage.comes_to(WayIn::Away(Why::Unlinked)).await;
    let anew = way(1, 2);
    let tells = stage.nodes.serves(&anew.member);
    tell(&tells, 40);
    stage.link(std::slice::from_ref(&anew));
    stage.comes_to(WayIn::Away(Why::Behind)).await;
    tell(&tells, 100);
    stage.comes_to(WayIn::Through(Box::new(anew))).await;
}

#[tokio::test]
async fn a_refused_connection_has_the_members_that_refused_and_the_one_gone_through_asked_again() {
    let mut stage = Stage::trusting(100);
    let only = way(1, 1);
    stage.nodes.refuses(&only.member);
    stage.link(std::slice::from_ref(&only));
    stage.comes_to(WayIn::Away(Why::Untold)).await;
    let tells = stage.nodes.serves(&only.member);
    tell(&tells, 100);
    stage.refusing.send(WayIn::Away(Why::Untold)).unwrap();
    stage.comes_to(WayIn::Through(Box::new(only.clone()))).await;
    stage.nodes.refuses(&only.member);
    stage.refusing.send(WayIn::Through(Box::new(only))).unwrap();
    stage.comes_to(WayIn::Away(Why::Untold)).await;
}

#[tokio::test]
async fn a_halo_that_trusts_no_height_goes_through_a_linked_member_that_tells_any_head() {
    let mut stage = Stage::trusting(0);
    let only = way(1, 1);
    let tells = stage.nodes.serves(&only.member);
    tell(&tells, 0);
    stage.link(std::slice::from_ref(&only));
    stage.comes_to(WayIn::Through(Box::new(only))).await;
}
