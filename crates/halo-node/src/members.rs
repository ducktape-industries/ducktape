//! A member node's way to the other members of its network: a client whose every request goes over
//! halo to one of them that holds a link now, and waits for the first link while none does. Which
//! member is asked turns only when its link ends or the node asks for another.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Halo};
use node_client::Client;
use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::mesh::ways_linked;
use crate::tunnel::{Guide, Tunnel, Unopened, Way};

pub const SOCKET: &str = "members.sock";

pub struct Members {
    socket: PathBuf,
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
        self.refused |= before == Some(Unopened::Refused);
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

impl Drop for Members {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Members {
    pub fn through(halo: &Halo, dir: &Path) -> std::io::Result<Members> {
        let socket = dir.join(SOCKET);
        let tunnel = Tunnel::bind(&socket, Class::Member)?;
        let (order, dialing) = watch::channel(Vec::new());
        let order = Arc::new(order);
        let (linking, linked) = watch::channel(Vec::new());
        let moves = Arc::new(watch::Sender::new(0));
        let ordering = {
            let (order, me) = (order.clone(), halo.me().clone());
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
        let moving = {
            let (mut linked, moves) = (linked.clone(), moves.clone());
            async move {
                while linked.changed().await.is_ok() {
                    moves.send_modify(|moves| *moves += 1);
                }
            }
        };
        let accepting = tunnel.serve(halo.plane().clone(), EachLinked::of(linked.clone()))?;
        let tasks = vec![
            tokio::spawn(ordering).abort_handle(),
            tokio::spawn(linking).abort_handle(),
            tokio::spawn(moving).abort_handle(),
            accepting,
        ];
        Ok(Members {
            socket,
            order,
            linked,
            moves,
            tasks,
        })
    }

    pub fn client(&self) -> node_client::Result<Client> {
        Client::over_unix(self.socket.clone())
    }

    pub fn linked(&self) -> bool {
        !self.linked.borrow().is_empty()
    }

    pub async fn turn(&self) {
        let mut linked = self.linked.clone();
        let Some(asked) = self.asked() else {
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

    pub fn asked(&self) -> Option<PublicKey> {
        self.linked.borrow().first().map(|way| way.member.clone())
    }

    pub async fn turn_past(&self, asked: &[PublicKey]) {
        let mut linked = self.linked.clone();
        loop {
            let unasked = linked
                .wait_for(|ways| next_after(ways, asked).is_some())
                .await
                .map(|ways| next_after(&ways, asked));
            let Ok(Some(next)) = unasked else {
                return std::future::pending().await;
            };
            match self.leads(&next).await {
                Some(true) => return,
                Some(false) => {}
                None => return std::future::pending().await,
            }
        }
    }

    pub async fn turn_to(&self, member: &PublicKey) {
        self.leads(member).await;
    }

    async fn leads(&self, member: &PublicKey) -> Option<bool> {
        self.order.send_modify(|order| led(order, member));
        let mut linked = self.linked.clone();
        let first = |ways: &[Way]| ways.first().is_some_and(|way| way.member == *member);
        let turned = linked.wait_for(|ways| {
            let unlinked = !ways.iter().any(|way| way.member == *member);
            first(ways) || unlinked
        });
        turned.await.map(|ways| first(&ways)).ok()
    }

    pub fn moves(&self) -> watch::Receiver<u64> {
        self.moves.subscribe()
    }
}

fn next_after(ways: &[Way], asked: &[PublicKey]) -> Option<PublicKey> {
    let unasked = ways.iter().find(|way| !asked.contains(&way.member));
    unasked.map(|way| way.member.clone())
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
    fn a_member_that_links_after_every_other_was_asked_is_turned_to() {
        let [first, gone, later] = [0, 1, 2].map(|n| keys()[n].clone());
        let (order, _dialing) = watch::channel(vec![first.clone()]);
        let (linking, linked) = watch::channel(ways_of(std::slice::from_ref(&first)));
        let members = Members {
            socket: PathBuf::new(),
            order: Arc::new(order),
            linked,
            moves: Arc::new(watch::Sender::new(0)),
            tasks: Vec::new(),
        };
        let asked = [first.clone()];
        let mut turning = Box::pin(members.turn_past(&asked));
        assert!(turning.as_mut().now_or_never().is_none());

        let links = |member: &PublicKey| {
            members
                .order
                .send_modify(|order| order.push(member.clone()));
            linking.send_replace(ways_of(&[first.clone(), member.clone()]));
        };
        for joins in [&gone, &later] {
            links(joins);
            assert!(turning.as_mut().now_or_never().is_none());
            assert_eq!(members.order.borrow()[0], *joins);
        }
        linking.send_replace(ways_of(&[later.clone(), first.clone()]));
        assert!(turning.as_mut().now_or_never().is_some());
        assert_eq!(members.asked(), Some(later));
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
