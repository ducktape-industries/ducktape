//! The new start that is asked of this computer on the network: one row of the halo role's program, the height it was
//! last asked at. The halo hears it from every linked member that keeps a node, not from the one it goes through alone:
//! that one is most often this computer's own, and a node that no longer follows the chain is what a new start is for.
//! The member it goes through is believed, as in all the halo reads; what another tells counts once a closed epoch
//! proves it, so no member can start other members' computers again by itself. What stood there before a run is met by
//! it; a later height ends the run, for its process to start anew.
use std::sync::Arc;

use abi::role;
use abi::role::halo::STARTS_AGAIN;
use commonware_cryptography::ed25519::PublicKey;
use futures::{Stream, StreamExt as _};
use node_client::wire::Pushed;
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinSet};

use super::TARGET;
use super::run::Served;
use super::state::served_by;
use crate::light::Teller;
use crate::mesh::vouched::keyed;
use crate::mesh::way_in::WayIn;
use crate::tunnel::{ToMember, Way};
use crate::{Error, Registration, Seek, Sought};

/// Whom a run hears that it is asked to start again, and what it was asked before.
#[derive(Clone)]
pub(crate) struct Again {
    /// Each member the halo holds a link to.
    pub(crate) members: watch::Receiver<Vec<Way>>,
    /// The one of them the halo goes through.
    pub(crate) way_in: watch::Receiver<WayIn>,
    /// The height the run before this one was asked at, which ended it.
    pub(crate) met: Option<u64>,
}

/// The newest height asked at that this run has met: the one it was handed, or else what stood as it began, by the
/// first word of the member the halo goes through. None until that member told it.
struct Met(watch::Sender<Option<u64>>);

/// How a height a member told is found true.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    /// The halo goes through that member, and reads the row as it reads everything else.
    WayIn,
    /// A closed epoch proves the row.
    Proof,
}

/// One member's word, and whether the halo goes through that member now.
struct Word {
    member: PublicKey,
    way_in: watch::Receiver<WayIn>,
}

impl Word {
    fn by(&mut self) -> By {
        let way_in = self.way_in.borrow_and_update();
        match way_in.through() {
            Some(way) if way.member == self.member => By::WayIn,
            Some(_) | None => By::Proof,
        }
    }
}

impl Met {
    /// Whether this run has still to meet a height; none once the halo stops.
    async fn is_owed(&self, at: u64, word: &mut Word) -> Option<bool> {
        let mut met = self.0.subscribe();
        loop {
            let known = *met.borrow_and_update();
            if let Some(known) = known {
                return Some(at > known);
            }
            if word.by() == By::WayIn {
                self.0.send_if_modified(|met| {
                    let is_first = met.is_none();
                    met.get_or_insert(at);
                    is_first
                });
                continue;
            }
            tokio::select! {
                told = met.changed() => told.ok()?,
                moved = word.way_in.changed() => moved.ok()?,
            }
        }
    }
}

/// A height a member told the row holds, and the block it told it at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Told {
    at: u64,
    told: u64,
}

/// One follow of the row, whose first answer comes in parts.
#[derive(Default)]
struct Telling {
    seed: Option<u64>,
}

impl Telling {
    fn told(&mut self, pushed: &Pushed) -> Option<Told> {
        let (at, told) = match pushed {
            Pushed::Seed { entries, .. } => {
                if let Some((_, height)) = entries.last() {
                    self.seed = read(height);
                }
                return None;
            }
            Pushed::Seeded { height } => (self.seed.take(), *height),
            Pushed::Block { height, writes, .. } => {
                let (_, written) = writes.last()?;
                (written.as_deref().and_then(read), *height)
            }
            Pushed::Answer { .. } | Pushed::Flushed { .. } => return None,
        };
        let at = at.unwrap_or_default();
        Some(Told { at, told })
    }
}

fn read(height: &[u8]) -> Option<u64> {
    abi::decode(height).ok()
}

impl Again {
    pub(crate) async fn asked(
        self,
        served: Arc<Served>,
        me: Vec<u8>,
        registration: watch::Receiver<Registration>,
    ) -> Error {
        let met = Arc::new(Met(watch::Sender::new(self.met)));
        let row = keyed(STARTS_AGAIN.as_bytes(), &me);
        let mut nth: u64 = 0;
        let first = first_asked(self.members, |way: Way| {
            nth += 1;
            let socket = served.home.join(format!("again-{nth}.sock"));
            let follower = Follower {
                served: served.clone(),
                met: met.clone(),
                row: row.clone(),
                registration: registration.clone(),
                word: Word {
                    member: way.member,
                    way_in: self.way_in.clone(),
                },
            };
            async move {
                let plane = follower.served.plane.clone();
                match ToMember::over(plane, follower.word.member.clone(), &socket) {
                    Ok(member) => follower.asked_by(&member).await,
                    Err(why) => {
                        unreached(&why);
                        None
                    }
                }
            }
        });
        let Some(at) = first.await else {
            return Error::Stopped;
        };
        tracing::info!(
            target: TARGET,
            event = "asked_again",
            at,
            "the network asks this computer to start again"
        );
        Error::AskedAgain { at }
    }
}

/// Follows each linked member for as long as its link lasts, and answers the height the first of them says this
/// computer is asked to start again at; none once the halo's links end with it.
async fn first_asked<F>(
    mut members: watch::Receiver<Vec<Way>>,
    mut follow: impl FnMut(Way) -> F,
) -> Option<u64>
where
    F: Future<Output = Option<u64>> + Send + 'static,
{
    let mut following = JoinSet::new();
    let mut followed: Vec<(Way, AbortHandle)> = Vec::new();
    loop {
        let linked = members.borrow_and_update().clone();
        followed.retain(|(way, follower)| {
            let is_linked = linked.contains(way);
            if !is_linked {
                follower.abort();
            }
            is_linked
        });
        for way in linked {
            let is_followed = followed.iter().any(|(held, _)| *held == way);
            if !is_followed {
                followed.push((way.clone(), following.spawn(follow(way))));
            }
        }
        tokio::select! {
            Some(ended) = following.join_next() => {
                if let Ok(Some(at)) = ended {
                    return Some(at);
                }
            }
            moved = members.changed() => moved.ok()?,
        }
    }
}

struct Follower {
    served: Arc<Served>,
    met: Arc<Met>,
    row: Vec<u8>,
    registration: watch::Receiver<Registration>,
    word: Word,
}

impl Follower {
    /// The height one member says this computer is asked at; none once the halo stops.
    async fn asked_by(self, member: &ToMember) -> Option<u64> {
        let Follower {
            served,
            met,
            row,
            mut registration,
            mut word,
        } = self;
        let client = member.client.clone().asking_as(served.key.clone());
        let teller = Teller::of(client.clone());
        let mut heads = served.newest.subscribe();
        let prefixes = [row.clone()];
        let is_owned = |held: &Registration| *held == Registration::Held;
        registration.wait_for(is_owned).await.ok()?;
        loop {
            let halo = program(&served).await?;
            let follow = || client.follow(&halo, &prefixes);
            let asking = "whether it is asked to start again";
            let stream = served_by(member, follow, &mut heads, &mut word.way_in, asking).await;
            let stream = stream.ok()?;
            let holds = |told, by| holds(&served, &teller, &halo, &row, told, by);
            if let Some(at) = heard(stream, &met, &mut word, holds).await {
                return Some(at);
            }
        }
    }
}

/// The height the row holds, found as `by` says; asked again at the member's next head while it can't be read, and none
/// once that member tells no more heads.
async fn holds(
    served: &Served,
    teller: &Teller,
    halo: &str,
    row: &[u8],
    told: Told,
    by: By,
) -> Option<u64> {
    let sought = [Seek {
        key: row.to_vec(),
        value: None,
    }];
    let mut height = told.told;
    loop {
        let found = match by {
            By::WayIn => served.light.seek(halo, &sought, told.told).await,
            By::Proof => {
                let light = &served.light;
                light.verified_by(teller, halo, &sought, told.told).await
            }
        };
        match found.as_deref() {
            Ok([Sought::Written(height), ..]) => return Some(read(height).unwrap_or_default()),
            Ok([Sought::Missing, ..] | []) => return Some(0),
            Err(why) => unread(told.at, why),
        }
        height = teller.past(height).await.ok()?;
    }
}

/// The height one follow of the row leads to that this run has still to meet; none once it ends.
async fn heard<S, F>(
    mut stream: S,
    met: &Met,
    word: &mut Word,
    holds: impl Fn(Told, By) -> F,
) -> Option<u64>
where
    S: Stream<Item = node_client::Result<Pushed>> + Unpin,
    F: Future<Output = Option<u64>>,
{
    let mut telling = Telling::default();
    while let Some(Ok(pushed)) = stream.next().await {
        let Some(told) = telling.told(&pushed) else {
            continue;
        };
        if !met.is_owed(told.at, word).await? {
            continue;
        }
        let held = holds(told, word.by()).await?;
        if met.is_owed(held, word).await? {
            return Some(held);
        }
    }
    None
}

async fn program(served: &Served) -> Option<String> {
    let halo_of = |roles: &Option<abi::Roles>| roles.as_ref()?.get(role::HALO).cloned();
    let mut roles = served.roles.subscribe();
    let roles = roles
        .wait_for(|roles| halo_of(roles).is_some())
        .await
        .ok()?;
    halo_of(&roles)
}

fn unreached(why: &Error) {
    tracing::warn!(
        target: TARGET,
        event = "ask_unfollowed",
        %why,
        "the halo has no way to ask a linked member whether this computer is asked to start again; it tries that member anew once their link is another"
    );
}

fn unread(at: u64, why: &str) {
    tracing::warn!(
        target: TARGET,
        event = "ask_unread",
        at,
        %why,
        "the halo could not read that it is asked to start again; it tries again at that member's next head"
    );
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
    use futures::stream;
    use halo::Class;
    use halo::nat::Internet;
    use halo_lane::LANE as HALO_LANE;

    use super::*;
    use crate::reach::tests::{HOME, MEETING, OTHER_HOME, open};

    type Pushes = Vec<node_client::Result<Pushed>>;

    fn entry(at: u64) -> (Vec<u8>, Vec<u8>) {
        (b"row".to_vec(), abi::encode(&at))
    }

    fn seeded(height: u64, at: Option<u64>) -> Pushes {
        let entries = at.map(entry).into_iter().collect();
        vec![
            Ok(Pushed::Seed { height, entries }),
            Ok(Pushed::Seeded { height }),
        ]
    }

    fn written(height: u64, at: Option<u64>) -> Pushes {
        vec![Ok(Pushed::Block {
            height,
            root: abi::Root([0; 32]),
            writes: vec![(b"row".to_vec(), at.map(|at| abi::encode(&at)))],
            answers: Vec::new(),
        })]
    }

    fn way(seed: u64, ended: u64) -> Way {
        Way {
            member: PrivateKey::from_seed(seed).public_key(),
            since_ms: 0,
            ended,
        }
    }

    const OWN: u64 = 1;
    const OTHER: u64 = 2;

    fn met(at: Option<u64>) -> Met {
        Met(watch::Sender::new(at))
    }

    fn through_own() -> watch::Sender<WayIn> {
        watch::Sender::new(WayIn::Through(Box::new(way(OWN, 0))))
    }

    fn word_of(seed: u64, way_in: &watch::Sender<WayIn>) -> Word {
        Word {
            member: way(seed, 0).member,
            way_in: way_in.subscribe(),
        }
    }

    /// What a run hears of the node it goes through, whose every word stands.
    async fn hears(met: &Met, told: Vec<Pushes>) -> Option<u64> {
        let told = stream::iter(told.into_iter().flatten());
        let mut own = word_of(OWN, &through_own());
        let holds = |told: Told, by| {
            assert_eq!(by, By::WayIn);
            std::future::ready(Some(told.at))
        };
        heard(told, met, &mut own, holds).await
    }

    #[tokio::test]
    async fn a_run_meets_what_was_asked_before_it_and_a_later_ask_ends_it() {
        let first = vec![seeded(90, Some(40)), written(91, Some(91))];
        assert_eq!(hears(&met(None), first).await, Some(91));
        let again = met(Some(91));
        let same = vec![seeded(95, Some(91)), seeded(99, Some(91))];
        assert_eq!(hears(&again, same).await, None);
        let later = vec![written(120, Some(120))];
        assert_eq!(hears(&again, later).await, Some(120));
    }

    #[tokio::test]
    async fn the_ask_that_ended_the_last_run_ends_no_other_however_far_behind_a_member_is() {
        let met = met(Some(91));
        let behind = vec![seeded(80, Some(40)), written(91, Some(91))];
        assert_eq!(hears(&met, behind).await, None);
        let later = vec![seeded(130, Some(130))];
        assert_eq!(hears(&met, later).await, Some(130));
    }

    #[tokio::test]
    async fn an_ask_that_landed_while_the_halo_was_cut_off_is_heard_as_it_is_back() {
        let back = vec![seeded(5, None), seeded(60, None), seeded(70, Some(58))];
        assert_eq!(hears(&met(None), back).await, Some(58));
    }

    #[tokio::test]
    async fn a_row_taken_away_asks_nothing() {
        let gone = vec![seeded(90, Some(40)), written(91, None)];
        assert_eq!(hears(&met(None), gone).await, None);
    }

    #[tokio::test]
    async fn a_member_the_halo_does_not_go_through_starts_nothing_again_by_its_word() {
        let (way_in, met) = (through_own(), met(None));
        let made_up = [seeded(90, Some(u64::MAX)), written(91, Some(u64::MAX))];
        let made_up = stream::iter(made_up.into_iter().flatten());
        let mut other = word_of(OTHER, &way_in);
        let proven = |_, by| {
            assert_eq!(by, By::Proof);
            std::future::ready(Some(40))
        };
        let told_first = heard(made_up, &met, &mut other, proven);
        let own = hears(&met, vec![seeded(90, Some(40))]);
        let (by_its_word, own) = futures::future::join(told_first, own).await;
        assert_eq!((by_its_word, own), (None, None));
        let asked = vec![written(120, Some(120))];
        assert_eq!(hears(&met, asked).await, Some(120), "nor is it met");
    }

    #[tokio::test]
    async fn a_member_that_goes_silent_keeps_no_ask_from_the_others() {
        let (linking, members) = watch::channel(vec![way(OWN, 0)]);
        let (way_in, met) = (through_own(), Arc::new(met(None)));
        let mut known = met.0.subscribe();
        let first = first_asked(members, |member: Way| {
            let met = met.clone();
            let mut word = Word {
                member: member.member.clone(),
                way_in: way_in.subscribe(),
            };
            async move {
                let says = match member == way(OWN, 0) {
                    true => stream::iter(seeded(80, Some(40)))
                        .chain(stream::pending())
                        .left_stream(),
                    false => stream::iter(seeded(95, Some(91))).right_stream(),
                };
                let proven = |told: Told, by| {
                    assert_eq!(by, By::Proof);
                    std::future::ready(Some(told.at))
                };
                heard(says, &met, &mut word, proven).await
            }
        });
        let linking_another = async {
            known.wait_for(Option::is_some).await.unwrap();
            linking.send_replace(vec![way(OWN, 0), way(OTHER, 0)]);
            std::future::pending::<()>().await
        };
        tokio::select! {
            asked = first => assert_eq!(asked, Some(91)),
            () = linking_another => {}
        }
    }

    #[tokio::test]
    async fn a_run_meets_nothing_before_the_member_it_goes_through_told_what_stood() {
        let way_in = watch::Sender::new(WayIn::Asking);
        let met = met(None);
        let mut other = word_of(OTHER, &way_in);
        let owed = met.is_owed(91, &mut other);
        tokio::pin!(owed);
        assert!(futures::poll!(&mut owed).is_pending());
        way_in.send_replace(WayIn::Through(Box::new(way(OTHER, 0))));
        assert_eq!(owed.await, Some(false), "it is the way in now");
        assert_eq!(*met.0.borrow(), Some(91));
    }

    fn halo(context: &runtime::Context, seed: u64, udp: halo::Udp) -> halo::Halo {
        let lane = halo::Lane {
            name: HALO_LANE.to_owned(),
            id: 1,
            cap: Class::Member,
            enabled: true,
            pinned: false,
            since: 0,
        };
        let config = halo::Config {
            egress_bytes_per_sec: None,
            udp,
            door: None,
            reach: halo::Https::shared(),
            queues: halo::Queues::default(),
            admission: None,
            connections: Arc::default(),
            lanes: Some(vec![lane]),
        };
        halo::Halo::start(context, PrivateKey::from_seed(seed), config).unwrap()
    }

    /// Asks a member until it serves, which it does the second time it is asked.
    async fn served_when_asked_again(
        member: &ToMember,
        heads: &watch::Sender<u64>,
        way_in: &watch::Sender<WayIn>,
    ) {
        let times = AtomicUsize::new(0);
        let ask = || {
            let is_first = times.fetch_add(1, Ordering::SeqCst) == 0;
            let status = is_first.then(|| member.client.status());
            async move {
                match status {
                    Some(status) => status.await.map(drop),
                    None => Ok(()),
                }
            }
        };
        let (mut heads, mut way_in) = (heads.subscribe(), way_in.subscribe());
        let served = served_by(member, ask, &mut heads, &mut way_in, "status").await;
        served.unwrap();
    }

    #[test]
    fn a_member_that_keeps_no_node_is_asked_at_no_head_but_once_the_way_in_moves() {
        runtime::Runner::default().start(|context| async move {
            let internet = Internet::default();
            let started = |label: &'static str, seed: u64, public| {
                let (udp, at) = open(public, &internet);
                let member = halo(&context.child(label), seed, udp);
                let seat = crate::mesh::seat_at(member.me().clone(), &at, true);
                (member, seat)
            };
            let (here, own_seat) = started("here", 1, MEETING);
            let (node, node_seat) = started("node", 2, HOME);
            let (nodeless, nodeless_seat) = started("nodeless", 3, OTHER_HOME);
            for member in [&node, &nodeless] {
                member.seat([own_seat.clone()]);
            }
            here.seat([node_seat, nodeless_seat]);
            here.linked(node.me()).await;
            here.linked(nodeless.me()).await;
            let dir = tempfile::tempdir().unwrap();
            let over = |member: &halo::Halo, socket: &str| {
                let plane = here.plane().clone();
                ToMember::over(plane, member.me().clone(), &dir.path().join(socket)).unwrap()
            };
            let to_node = over(&node, "node.sock");
            let to_nodeless = over(&nodeless, "nodeless.sock");
            let taking = node.plane().streams(HALO_LANE, 4).unwrap();
            let node_fails_each = async { while taking.accept().await.is_some() {} };
            let newest = watch::Sender::new(0_u64);
            let heads_go_on = async {
                loop {
                    newest.send_modify(|height| *height += 1);
                    tokio::task::yield_now().await;
                }
            };
            let way_in = watch::Sender::new(WayIn::Asking);
            let asked = async {
                served_when_asked_again(&to_node, &newest, &way_in).await;
                let mut served = Box::pin(served_when_asked_again(&to_nodeless, &newest, &way_in));
                let heads_after_it_answered = async {
                    while !to_nodeless.keeps_no_node() {
                        tokio::task::yield_now().await;
                    }
                    let mut heads = newest.subscribe();
                    let then = *heads.borrow_and_update();
                    heads.wait_for(|now| *now > then + 100).await.unwrap();
                };
                tokio::select! {
                    () = &mut served => panic!("it was asked at a head"),
                    () = heads_after_it_answered => {}
                }
                way_in.send_replace(WayIn::Through(Box::new(way(OWN, 0))));
                served.await;
            };
            tokio::select! {
                () = asked => {}
                () = node_fails_each => {}
                () = heads_go_on => {}
            }
        });
    }

    #[tokio::test]
    async fn a_member_is_followed_anew_once_its_link_is_another() {
        let (linking, members) = watch::channel(vec![way(OWN, 0)]);
        let first = first_asked(members, |member: Way| async move {
            match member.ended {
                0 => std::future::pending().await,
                _ => Some(91),
            }
        });
        let relinking = async {
            linking.send_replace(vec![way(OWN, 1)]);
            std::future::pending::<()>().await
        };
        tokio::select! {
            asked = first => assert_eq!(asked, Some(91)),
            () = relinking => {}
        }
    }
}
