//! A member node's way to the other members of its network: a client whose every request goes over
//! halo to one of them that holds a link now, and waits for the first link while none does. Which
//! member is asked turns only when its link ends or the node asks for another. An ask of one member
//! has a client of its own, whose every request goes to that member or fails.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Halo, Plane, Transport};
use node_client::Client;
use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::mesh::ways_linked;
use crate::tunnel::{Guide, Tunnel, Unopened, Way};

pub const SOCKET: &str = node_home::names::MEMBERS;

/// Serves a tunnel to one member over the plane its links are of.
type Serving = Box<dyn Fn(Tunnel, ToOne) -> std::io::Result<AbortHandle> + Send + Sync>;

pub struct Members {
    socket: PathBuf,
    dir: PathBuf,
    serving: Serving,
    asks: AtomicU64,
    order: Arc<watch::Sender<Vec<PublicKey>>>,
    linked: watch::Receiver<Vec<Way>>,
    moves: Arc<watch::Sender<u64>>,
    tasks: Vec<AbortHandle>,
}

/// Takes a connection to each linked member in turn until one opens it, and closes it once a member
/// refused and no other opened it.
#[derive(Clone)]
struct EachLinked {
    linked: watch::Receiver<Vec<Way>>,
    untried: std::vec::IntoIter<Way>,
    refused: bool,
}

impl EachLinked {
    fn of(mut linked: watch::Receiver<Vec<Way>>) -> EachLinked {
        linked.mark_changed();
        EachLinked {
            linked,
            untried: Vec::new().into_iter(),
            refused: false,
        }
    }
}

impl Guide for EachLinked {
    async fn next(&mut self, before: Option<Unopened>) -> Option<PublicKey> {
        self.refused |= matches!(before, Some(Unopened::NoNode | Unopened::Refused));
        loop {
            if let Some(way) = self.untried.next() {
                return Some(way.member);
            }
            if self.refused {
                return None;
            }
            self.linked.changed().await.ok()?;
            self.untried = self.linked.borrow_and_update().clone().into_iter();
        }
    }
}

#[derive(Clone)]
struct ToOne {
    member: PublicKey,
    linked: watch::Receiver<Vec<Way>>,
    unopened: Arc<watch::Sender<Option<Unopened>>>,
}

impl Guide for ToOne {
    async fn next(&mut self, before: Option<Unopened>) -> Option<PublicKey> {
        let unlinked = || {
            let ways = self.linked.borrow();
            let linked = ways.iter().any(|way| way.member == self.member);
            (!linked).then_some(Unopened::Unlinked)
        };
        match before.or_else(unlinked) {
            Some(why) => {
                self.unopened.send_replace(Some(why));
                None
            }
            None => Some(self.member.clone()),
        }
    }
}

pub struct Ask {
    member: PublicKey,
    socket: PathBuf,
    unopened: watch::Receiver<Option<Unopened>>,
    accepting: AbortHandle,
}

impl Ask {
    pub fn member(&self) -> &PublicKey {
        &self.member
    }

    pub fn client(&self) -> node_client::Result<Client> {
        Client::over_unix(self.socket.clone())
    }

    pub fn unopened(&self) -> Option<Unopened> {
        *self.unopened.borrow()
    }
}

impl Drop for Ask {
    fn drop(&mut self) {
        self.accepting.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

impl Drop for Members {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Members {
    pub fn through(halo: &Halo, dir: &Path) -> std::io::Result<Members> {
        let (order, dialing) = watch::channel(Vec::new());
        let order = Arc::new(order);
        let (linking, linked) = watch::channel(Vec::new());
        let mut members = Members::over(halo.plane().clone(), dir, order.clone(), linked)?;
        let ordering = {
            let me = halo.me().clone();
            let (members, mut changed) = (halo.members().clone(), halo.membership_changed());
            async move {
                loop {
                    let others = members.others(&me);
                    let seated = others.into_iter().map(|other| other.key).collect();
                    order.send_modify(|order| reseated(order, seated, &me));
                    let unseats = changed.changed().await.is_err();
                    if unseats {
                        return;
                    }
                }
            }
        };
        let linking = ways_linked(halo.peering(), dialing, linking);
        members.tasks.extend([
            tokio::spawn(ordering).abort_handle(),
            tokio::spawn(linking).abort_handle(),
        ]);
        Ok(members)
    }

    /// Its members over any plane: `linked` says which of them hold a link now, the one asked first
    /// leading, and whoever says it has it follow `order`, where a turn moves a member.
    pub fn over<T: Transport>(
        plane: Plane<T>,
        dir: &Path,
        order: Arc<watch::Sender<Vec<PublicKey>>>,
        linked: watch::Receiver<Vec<Way>>,
    ) -> std::io::Result<Members> {
        let tunnel = Tunnel::bind(&dir.join(SOCKET), Class::Member)?;
        let socket = tunnel.path().to_owned();
        let moves = Arc::new(watch::Sender::new(0));
        let moving = {
            let (mut linked, moves) = (linked.clone(), moves.clone());
            async move {
                while linked.changed().await.is_ok() {
                    moves.send_modify(|moves| *moves += 1);
                }
            }
        };
        let accepting = tunnel.serve(plane.clone(), EachLinked::of(linked.clone()))?;
        let tasks = vec![tokio::spawn(moving).abort_handle(), accepting];
        Ok(Members {
            socket,
            dir: dir.to_owned(),
            serving: Box::new(move |tunnel, guide| tunnel.serve(plane.clone(), guide)),
            asks: AtomicU64::new(0),
            order,
            linked,
            moves,
            tasks,
        })
    }

    pub fn client(&self) -> node_client::Result<Client> {
        Client::over_ways(self.socket.clone(), self.moves())
    }

    pub fn ask(&self, way: &Way) -> std::io::Result<Ask> {
        let nth = self.asks.fetch_add(1, Ordering::Relaxed);
        let at = self.dir.join(format!("ask-{nth}.sock"));
        let tunnel = Tunnel::bind(&at, Class::Member)?;
        let socket = tunnel.path().to_owned();
        let (telling, unopened) = watch::channel(None);
        let guide = ToOne {
            member: way.member.clone(),
            linked: self.linked.clone(),
            unopened: Arc::new(telling),
        };
        let accepting = (self.serving)(tunnel, guide)?;
        Ok(Ask {
            member: way.member.clone(),
            socket,
            unopened,
            accepting,
        })
    }

    pub fn untried(&self, tried: &[Way]) -> Option<Way> {
        untried(&self.linked.borrow(), tried)
    }

    /// The way to `member`, once a link leads to it.
    pub async fn way_to(&self, member: &PublicKey) -> Way {
        let mut linked = self.linked.clone();
        loop {
            let way = (linked.borrow_and_update().iter())
                .find(|way| way.member == *member)
                .cloned();
            if let Some(way) = way {
                return way;
            }
            let ended = linked.changed().await.is_err();
            if ended {
                return std::future::pending().await;
            }
        }
    }

    pub async fn links_past(&self, tried: &[Way]) {
        let mut linked = self.linked.clone();
        let links = linked.wait_for(|ways| untried(ways, tried).is_some());
        let ended = links.await.is_err();
        if ended {
            std::future::pending().await
        }
    }

    pub fn linked(&self) -> bool {
        !self.linked.borrow().is_empty()
    }

    pub async fn turn(&self) {
        let mut linked = self.linked.clone();
        let leading = linked.borrow().first().map(|way| way.member.clone());
        let Some(asked) = leading else {
            return;
        };
        self.order.send_modify(|order| turned(order, &asked));
        let turned = linked.wait_for(|ways| {
            let alone = ways.len() < 2;
            let another = ways.first().is_some_and(|way| way.member != asked);
            alone || another
        });
        let _ = turned.await;
    }

    pub async fn turn_to(&self, member: &PublicKey) {
        self.order.send_modify(|order| led(order, member));
        let mut linked = self.linked.clone();
        let turned = linked.wait_for(|ways| {
            let leads = ways.first().is_some_and(|way| way.member == *member);
            let unlinked = !ways.iter().any(|way| way.member == *member);
            leads || unlinked
        });
        let _ = turned.await;
    }

    pub fn moves(&self) -> watch::Receiver<u64> {
        self.moves.subscribe()
    }
}

fn untried(ways: &[Way], tried: &[Way]) -> Option<Way> {
    ways.iter().find(|way| !tried.contains(way)).cloned()
}

fn reseated(order: &mut Vec<PublicKey>, seated: Vec<PublicKey>, me: &PublicKey) {
    order.retain(|member| seated.contains(member));
    let mut joined: Vec<PublicKey> = seated
        .into_iter()
        .filter(|member| !order.contains(member))
        .collect();
    joined.sort();
    let after_me = joined.partition_point(|member| member < me);
    joined.rotate_left(after_me);
    order.extend(joined);
}

fn turned(order: &mut Vec<PublicKey>, asked: &PublicKey) {
    let kept = order.len();
    order.retain(|member| member != asked);
    let still_seated = order.len() < kept;
    if still_seated {
        order.push(asked.clone());
    }
}

fn led(order: &mut [PublicKey], by: &PublicKey) {
    let Some(at) = order.iter().position(|member| member == by) else {
        return;
    };
    order[..=at].rotate_right(1);
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use futures::FutureExt as _;

    use super::*;

    fn keys() -> Vec<PublicKey> {
        let mut keys: Vec<PublicKey> = (1..=4)
            .map(|seed| PrivateKey::from_seed(seed).public_key())
            .collect();
        keys.sort();
        keys
    }

    #[test]
    fn each_node_starts_from_the_member_after_its_own_key() {
        let keys = keys();
        let mut order = Vec::new();
        let seated = vec![keys[3].clone(), keys[0].clone(), keys[1].clone()];
        reseated(&mut order, seated, &keys[2]);
        assert_eq!(order, [keys[3].clone(), keys[0].clone(), keys[1].clone()]);
    }

    #[test]
    fn a_member_asked_in_vain_goes_last_and_stays_there_while_others_come_and_go() {
        let keys = keys();
        let mut order = keys[..3].to_vec();
        turned(&mut order, &keys[0]);
        assert_eq!(order, [keys[1].clone(), keys[2].clone(), keys[0].clone()]);
        let seated = vec![keys[0].clone(), keys[2].clone(), keys[3].clone()];
        reseated(&mut order, seated, &keys[1]);
        assert_eq!(order, [keys[2].clone(), keys[0].clone(), keys[3].clone()]);
        turned(&mut order, &keys[1]);
        assert_eq!(order.len(), 3);
    }

    fn ways_of(members: &[PublicKey]) -> Vec<Way> {
        let way = |member: &PublicKey| Way {
            member: member.clone(),
            since_ms: 0,
            ended: 0,
        };
        members.iter().map(way).collect()
    }

    #[test]
    fn a_connection_a_member_refuses_goes_on_to_the_next_and_closes_once_none_is_left() {
        let [refuses, unlinked] = [0, 1].map(|n| keys()[n].clone());
        let ways = ways_of(&[refuses.clone(), unlinked.clone()]);
        let (_linking, linked) = watch::channel(ways);
        let mut guide = EachLinked::of(linked);
        let mut next = |before| guide.next(before).now_or_never();
        assert_eq!(next(None), Some(Some(refuses)));
        assert_eq!(next(Some(Unopened::Refused)), Some(Some(unlinked)));
        assert_eq!(next(Some(Unopened::Unlinked)), Some(None));
    }

    #[test]
    fn a_connection_waits_for_the_next_link_while_no_member_answered_it() {
        let member = keys()[0].clone();
        let (linking, linked) = watch::channel(Vec::new());
        let mut guide = EachLinked::of(linked);
        let mut next = |before| guide.next(before).now_or_never();
        assert_eq!(next(None), None);
        linking.send_replace(ways_of(std::slice::from_ref(&member)));
        assert_eq!(next(None), Some(Some(member.clone())));
        assert_eq!(next(Some(Unopened::Unlinked)), None);
        linking.send_replace(ways_of(std::slice::from_ref(&member)));
        assert_eq!(next(Some(Unopened::Unlinked)), Some(Some(member)));
    }

    #[test]
    fn every_connection_of_an_ask_goes_to_its_member_and_none_to_another() {
        let [asked, other] = [0, 1].map(|n| keys()[n].clone());
        let (linking, linked) = watch::channel(ways_of(&[other.clone(), asked.clone()]));
        let (telling, unopened) = watch::channel(None);
        let mut first = ToOne {
            member: asked.clone(),
            linked,
            unopened: Arc::new(telling),
        };
        let mut second = first.clone();
        for connection in [&mut first, &mut second] {
            let next = connection.next(None).now_or_never();
            assert_eq!(next, Some(Some(asked.clone())));
        }
        assert_eq!(*unopened.borrow(), None);
        let refused = Some(Unopened::Refused);
        assert_eq!(second.next(refused).now_or_never(), Some(None));
        assert_eq!(*unopened.borrow(), refused);
        linking.send_replace(ways_of(&[other]));
        assert_eq!(first.next(None).now_or_never(), Some(None));
        assert_eq!(*unopened.borrow(), Some(Unopened::Unlinked));
    }

    #[test]
    fn a_member_is_tried_once_and_again_only_once_its_link_ended_and_came_back() {
        let ways = ways_of(&keys()[..2]);
        assert_eq!(untried(&ways, &[]), Some(ways[0].clone()));
        assert_eq!(untried(&ways, &ways[..1]), Some(ways[1].clone()));
        assert_eq!(untried(&ways, &ways), None);
        let mut back = ways.clone();
        back[0].ended += 1;
        assert_eq!(untried(&back, &ways), Some(back[0].clone()));
    }

    #[test]
    fn a_member_turned_to_leads_and_the_others_keep_their_order() {
        let keys = keys();
        let mut order = keys[..3].to_vec();
        led(&mut order, &keys[2]);
        assert_eq!(order, [keys[2].clone(), keys[0].clone(), keys[1].clone()]);
        led(&mut order, &keys[3]);
        assert_eq!(order, [keys[2].clone(), keys[0].clone(), keys[1].clone()]);
    }
}
