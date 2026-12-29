//! How a halo that no trusted validator answered finds its way back to its network. Meeting a member
//! and trusting it are two steps: any member may carry the proofs that move the trust, and the relay
//! the halo goes on through is a validator the moved trust names, or a member the halo was given.
use std::collections::HashMap;

use commonware_cryptography::ed25519::PublicKey;
use futures::future::{BoxFuture, FutureExt as _, Shared};
use futures::{Stream, StreamExt as _};
use halo::{Class, Peering, Seat};
use light::Trust;
use node_client::wire::Head;
use seating::seating;

use super::{Mesh, TARGET, joined_lanes};
use crate::tunnel::{Tunnel, Way, ways};
use crate::{Error, Result};

/// Ends once asking the member again may tell more than it told.
type Again = Shared<BoxFuture<'static, ()>>;

/// What became of asking a member to carry the trust on.
pub(super) enum Carried {
    /// Its proofs moved the trust as far as they lead.
    On(Again),
    Unanswered(Error, Again),
    /// Its proofs do not lead on from the trust, and no later ones will.
    Refused(node_client::Unfollowed),
}

/// A member whose link is waited for, once what it was asked before has nothing left to tell.
pub(super) struct Awaited {
    member: PublicKey,
    past: Option<Again>,
}

/// What a halo on its way back needs of the members it knows.
pub(super) trait Members {
    fn known(&self) -> Vec<Seat>;

    fn relays(&self) -> Result<Relays>;

    async fn linked(&mut self, awaited: Vec<Awaited>) -> Option<PublicKey>;

    async fn carried(&mut self, member: &PublicKey) -> Result<Carried>;
}

/// Whom the halo goes on through: a validator it trusts, or a member it was given, which is this
/// computer's own node or the one it joined through and need be no validator.
pub(super) struct Relays {
    trust: Option<Trust>,
    given: Vec<PublicKey>,
}

impl Relays {
    pub(super) fn takes(&self, key: &PublicKey) -> bool {
        let trusted = self.trust.as_ref().is_none_or(|trust| {
            trust
                .validators
                .iter()
                .any(|validator| validator.as_slice() == key.as_ref())
        });
        trusted || self.given.contains(key)
    }
}

pub(super) async fn met(members: &mut impl Members, unreached: Error) -> Result<PublicKey> {
    let mut asked: HashMap<PublicKey, Option<Again>> = HashMap::new();
    loop {
        let relays = members.relays()?;
        let awaited = awaited(&members.known(), &relays, &asked);
        let awaiting = awaited.len();
        tracing::info!(
            target: TARGET,
            event = "halo_network_away",
            why = %unreached,
            members = awaiting,
            asked = asked.len(),
            "no validator the halo trusts answered; it goes on through the first member it knows whose link opens"
        );
        let Some(member) = members.linked(awaited).await else {
            return Err(unreached);
        };
        if relays.takes(&member) {
            tracing::info!(
                target: TARGET,
                event = "halo_network_back",
                relay = %member,
                "a link to a validator the halo trusts, or to a member it was given, opened; it goes on through it"
            );
            return Ok(member);
        }
        let again = match members.carried(&member).await? {
            Carried::On(again) => Some(again),
            Carried::Unanswered(why, again) => {
                tracing::info!(
                    target: TARGET,
                    event = "halo_trust_unanswered",
                    %member,
                    %why,
                    "a member gave no proofs that lead on; it is asked again once a link to it ends or it links anew"
                );
                Some(again)
            }
            Carried::Refused(why) => {
                tracing::warn!(
                    target: TARGET,
                    event = "halo_trust_unlinked",
                    %member,
                    %why,
                    "a member's proofs do not lead on from the validators the halo trusts; it asks the next member, and joining the halo again names new ones to trust"
                );
                None
            }
        };
        asked.insert(member, again);
    }
}

fn awaited(
    known: &[Seat],
    relays: &Relays,
    asked: &HashMap<PublicKey, Option<Again>>,
) -> Vec<Awaited> {
    let keys = known.iter().map(|seat| &seat.key);
    let (trusted, others): (Vec<&PublicKey>, Vec<&PublicKey>) =
        keys.partition(|key| relays.takes(key));
    let trusted = trusted.into_iter().map(|member| Awaited {
        member: member.clone(),
        past: None,
    });
    let others = others.into_iter().filter_map(|member| {
        let past = match asked.get(member) {
            Some(None) => return None,
            Some(Some(again)) => Some(again.clone()),
            None => None,
        };
        Some(Awaited {
            member: member.clone(),
            past,
        })
    });
    trusted.chain(others).collect()
}

async fn first_linked<F>(
    awaited: Vec<Awaited>,
    linked: impl Fn(PublicKey) -> F,
) -> Option<PublicKey>
where
    F: std::future::Future<Output = ()>,
{
    let linked = &linked;
    let mut links: futures::stream::FuturesUnordered<_> = awaited
        .into_iter()
        .map(|Awaited { member, past }| async move {
            if let Some(past) = past {
                past.await;
            }
            linked(member.clone()).await;
            member
        })
        .collect();
    links.next().await
}

fn way_to(peering: &Peering, member: &PublicKey) -> Option<Way> {
    ways(std::slice::from_ref(member), &peering.connected()).pop()
}

async fn relinked(peering: Peering, member: PublicKey, over: Option<Way>) {
    loop {
        let mut changes = peering.link_changes(&member);
        let held = way_to(&peering, &member);
        let another = held.is_some() && held != over;
        if another {
            return;
        }
        let _ = changes.changed().await;
    }
}

async fn went_on(
    mut heads: impl Stream<Item = node_client::Result<Head>> + Unpin,
    epoch_length: u64,
    height: u64,
) {
    let epoch = |height: u64| height.checked_div(epoch_length);
    while let Some(Ok(head)) = heads.next().await {
        if epoch(head.height) > epoch(height) {
            return;
        }
    }
    std::future::pending().await
}

impl Members for Mesh {
    fn known(&self) -> Vec<Seat> {
        let me = self.halo.me();
        self.seats()
            .into_iter()
            .filter(|seat| seat.key != *me)
            .collect()
    }

    fn relays(&self) -> Result<Relays> {
        let light = self.light.as_deref();
        let trust = light.map(crate::LightNode::trusted).transpose();
        let beside = self.local.as_ref().map(|route| route.key.clone());
        let entry = self.book.entry().map(|entry| entry.key);
        Ok(Relays {
            trust: trust.map_err(Error::Setup)?,
            given: beside.into_iter().chain(entry).collect(),
        })
    }

    async fn linked(&mut self, awaited: Vec<Awaited>) -> Option<PublicKey> {
        self.halo.seat(self.seats());
        let halo = &self.halo;
        first_linked(awaited, |member| async move { halo.linked(&member).await }).await
    }

    async fn carried(&mut self, member: &PublicKey) -> Result<Carried> {
        let peering = self.halo.peering();
        let over = way_to(&peering, member);
        let relinked = relinked(peering, member.clone(), over).boxed().shared();
        let Some(light) = self.light.clone() else {
            return Ok(Carried::On(relinked));
        };
        let tunnel = Tunnel::bind(&self.carrying, Class::Member)?;
        let client = tunnel.client()?.asking_as(self.key.clone());
        let _accepting = tunnel.serve_member(self.halo.clone(), member.clone())?;
        let halo = &self.halo;
        let told = halo.told_lanes(member);
        let kept = self.book.lanes();
        let carrying = async {
            let lanes = joined_lanes(told, kept).await?;
            halo.plane().lanes(lanes);
            let status = client.status().await?;
            light.followed(&client).await?;
            let seats = seating(&client, &self.key, &status).await?.seats;
            let heads = client.heads().await?;
            let went_on = went_on(heads, status.epoch_length, status.height);
            Ok::<_, Error>((seats, went_on.boxed()))
        };
        let carried = tokio::select! {
            carried = carrying => carried,
            () = halo.unlinked(member) => {
                Err(Error::Unrelayed("its link ended before it answered".to_owned()))
            }
        };
        match carried {
            Ok((seats, went_on)) => {
                self.book.add(seats);
                let either = futures::future::select(relinked, went_on);
                Ok(Carried::On(either.map(drop).boxed().shared()))
            }
            Err(Error::Unfollowed(unfollowed)) => Ok(match unfollowed {
                node_client::Unfollowed::Unanswered(why) => {
                    Carried::Unanswered(why.into(), relinked)
                }
                refused => Carried::Refused(refused),
            }),
            Err(kept @ Error::Setup(_)) => Err(kept),
            Err(why) => Ok(Carried::Unanswered(why, relinked)),
        }
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
    use halo::nat::Internet;
    use tokio::sync::oneshot;

    use super::*;
    use crate::reach::tests::{HOME, MEETING, OTHER_HOME, open};

    /// How a member answers the next time it is asked.
    enum Told {
        Carries(Trust, Vec<Seat>),
        Lags(oneshot::Receiver<()>),
        Drops(oneshot::Receiver<()>),
    }

    fn again(told: oneshot::Receiver<()>) -> Again {
        told.map(drop).boxed().shared()
    }

    fn key(seed: u64) -> PublicKey {
        PrivateKey::from_seed(seed).public_key()
    }

    fn seat(seed: u64) -> Seat {
        Seat {
            key: key(seed),
            halo: Some(format!("198.51.100.{seed}:9100")),
            https: None,
            validator: true,
        }
    }

    fn trusting(epoch: u64, seeds: &[u64]) -> Trust {
        let validators = seeds.iter().map(|seed| key(*seed).as_ref().to_vec());
        Trust {
            network: "pond".into(),
            epoch_length: 4,
            epoch,
            validators: validators.collect(),
        }
    }

    /// Members whose links are open from the start, and what each tells as it is asked. One with
    /// nothing left to tell refuses.
    struct Known {
        seats: Vec<Seat>,
        trust: Option<Trust>,
        given: Vec<PublicKey>,
        linked: Vec<PublicKey>,
        told: Vec<(PublicKey, Told)>,
        asked: Vec<PublicKey>,
    }

    impl Members for Known {
        fn known(&self) -> Vec<Seat> {
            self.seats.clone()
        }

        fn relays(&self) -> Result<Relays> {
            Ok(Relays {
                trust: self.trust.clone(),
                given: self.given.clone(),
            })
        }

        async fn linked(&mut self, awaited: Vec<Awaited>) -> Option<PublicKey> {
            let linked = &self.linked;
            first_linked(awaited, |member| async move {
                let open = linked.contains(&member);
                if !open {
                    std::future::pending::<()>().await;
                }
            })
            .await
        }

        async fn carried(&mut self, member: &PublicKey) -> Result<Carried> {
            self.asked.push(member.clone());
            let told = self.told.iter().position(|(teller, _)| teller == member);
            Ok(match told.map(|at| self.told.remove(at).1) {
                Some(Told::Carries(trust, seats)) => {
                    self.trust = Some(trust);
                    self.seats.extend(seats);
                    Carried::On(std::future::pending().boxed().shared())
                }
                Some(Told::Lags(on)) => Carried::On(again(on)),
                Some(Told::Drops(relinked)) => Carried::Unanswered(away(), again(relinked)),
                None => Carried::Refused(node_client::Unfollowed::Forged(light::Refused::Forged(
                    "another network's".into(),
                ))),
            })
        }
    }

    fn away() -> Error {
        Error::Setup("away".into())
    }

    #[tokio::test]
    async fn a_halo_whose_every_trusted_validator_was_replaced_goes_on_through_a_new_one() {
        let mut known = Known {
            seats: vec![seat(1), seat(5), seat(6)],
            trust: Some(trusting(3, &[1])),
            given: Vec::new(),
            linked: vec![key(5), key(6), key(9)],
            told: vec![(key(6), Told::Carries(trusting(8, &[9]), vec![seat(9)]))],
            asked: Vec::new(),
        };
        assert_eq!(met(&mut known, away()).await.unwrap(), key(9));
        assert_eq!(known.asked, [key(5), key(6)]);
    }

    #[tokio::test]
    async fn a_member_that_carried_the_trust_to_itself_becomes_the_relay() {
        let mut known = Known {
            seats: vec![seat(1), seat(5)],
            trust: Some(trusting(3, &[1])),
            given: Vec::new(),
            linked: vec![key(5)],
            told: vec![(key(5), Told::Carries(trusting(8, &[5]), Vec::new()))],
            asked: Vec::new(),
        };
        assert_eq!(met(&mut known, away()).await.unwrap(), key(5));
    }

    #[tokio::test]
    async fn a_member_the_halo_was_given_is_the_relay_though_it_is_no_validator() {
        let mut known = Known {
            seats: vec![seat(1), seat(5), seat(6)],
            trust: Some(trusting(3, &[1])),
            given: vec![key(6)],
            linked: vec![key(6)],
            told: Vec::new(),
            asked: Vec::new(),
        };
        assert_eq!(met(&mut known, away()).await.unwrap(), key(6));
        assert!(known.asked.is_empty());
    }

    #[tokio::test]
    async fn a_member_whose_proofs_link_to_nothing_trusted_is_never_the_relay() {
        let mut known = Known {
            seats: vec![seat(5), seat(6)],
            trust: Some(trusting(3, &[1])),
            given: Vec::new(),
            linked: vec![key(5), key(6)],
            told: Vec::new(),
            asked: Vec::new(),
        };
        assert!(met(&mut known, away()).await.is_err());
        assert_eq!(known.asked, [key(5), key(6)]);
    }

    #[tokio::test]
    async fn a_halo_with_no_member_to_wait_for_is_unreached() {
        let mut known = Known {
            seats: Vec::new(),
            trust: None,
            given: Vec::new(),
            linked: Vec::new(),
            told: Vec::new(),
            asked: Vec::new(),
        };
        assert!(met(&mut known, away()).await.is_err());
    }

    #[tokio::test]
    async fn starting_away_the_halo_goes_on_through_the_first_member_whose_link_opens() {
        let (open_1, opened_1) = tokio::sync::oneshot::channel::<()>();
        let (open_2, opened_2) = tokio::sync::oneshot::channel::<()>();
        let opened = [(key(1), opened_1), (key(2), opened_2)];
        let opened = std::sync::Mutex::new(std::collections::HashMap::from(opened));
        let linked = |member: PublicKey| {
            let link = opened.lock().unwrap().remove(&member).unwrap();
            async move {
                let _ = link.await;
            }
        };
        let awaited = [1, 2].map(|seed| Awaited {
            member: key(seed),
            past: None,
        });
        let mut waiting = Box::pin(first_linked(awaited.into(), linked));
        assert!(futures::poll!(&mut waiting).is_pending());
        open_2.send(()).unwrap();
        assert_eq!(waiting.await, Some(key(2)));
        drop(open_1);
    }

    #[test]
    fn the_validators_the_halo_trusts_are_awaited_first_and_a_member_that_refused_is_not() {
        let seats = [seat(1), seat(2), seat(3), seat(4)];
        let trust = trusting(3, &[2]);
        let (_open, relinked) = oneshot::channel();
        let asked = HashMap::from([
            (key(1), None),
            (key(2), None),
            (key(3), Some(again(relinked))),
        ]);
        let waits = |trust, given| {
            let relays = Relays { trust, given };
            let awaited = awaited(&seats, &relays, &asked).into_iter();
            let waits: Vec<_> = awaited
                .map(|each| (each.member, each.past.is_some()))
                .collect();
            waits
        };
        let trusted = [(key(2), false), (key(3), true), (key(4), false)];
        assert_eq!(waits(Some(trust.clone()), Vec::new()), trusted);
        let given = [(key(2), false), (key(4), false), (key(3), true)];
        assert_eq!(waits(Some(trust), vec![key(4)]), given);
        let everyone = [1, 2, 3, 4].map(|seed| (key(seed), false));
        assert_eq!(waits(None, Vec::new()), everyone);
    }

    async fn meets_after(told: fn(oneshot::Receiver<()>) -> Told) {
        let (opens, opened) = oneshot::channel();
        let mut known = Known {
            seats: vec![seat(1), seat(5)],
            trust: Some(trusting(3, &[1])),
            given: Vec::new(),
            linked: vec![key(5)],
            told: vec![
                (key(5), told(opened)),
                (key(5), Told::Carries(trusting(8, &[5]), Vec::new())),
            ],
            asked: Vec::new(),
        };
        let mut meeting = Box::pin(met(&mut known, away()));
        assert!(futures::poll!(&mut meeting).is_pending());
        opens.send(()).unwrap();
        assert_eq!(meeting.await.unwrap(), key(5));
        assert_eq!(known.asked, [key(5), key(5)]);
    }

    #[tokio::test]
    async fn the_only_member_that_can_carry_the_trust_is_asked_again_once_its_link_is_back() {
        meets_after(Told::Drops).await;
    }

    #[tokio::test]
    async fn a_member_still_catching_up_is_asked_again_once_it_went_on() {
        meets_after(Told::Lags).await;
    }

    #[tokio::test]
    async fn a_member_went_on_once_it_tells_a_head_in_a_later_epoch() {
        let head = |height| {
            Ok(Head {
                height,
                id: [0; 32],
                time: 0,
            })
        };
        let within = futures::stream::iter([head(5), head(7)]);
        assert!(futures::poll!(Box::pin(went_on(within, 4, 5))).is_pending());
        let past = futures::stream::iter([head(7), head(8)]);
        assert!(futures::poll!(Box::pin(went_on(past, 4, 5))).is_ready());
        let no_epochs = futures::stream::iter([head(9)]);
        assert!(futures::poll!(Box::pin(went_on(no_epochs, 0, 5))).is_pending());
    }

    fn halo(context: &runtime::Context, seed: u64, udp: halo::Udp) -> halo::Halo {
        let config = halo::Config {
            egress_bytes_per_sec: None,
            udp,
            door: None,
            reach: halo::Https::shared(),
            queues: halo::Queues::default(),
            admission: None,
            connections: std::sync::Arc::default(),
            lanes: None,
        };
        halo::Halo::start(context, PrivateKey::from_seed(seed), config).unwrap()
    }

    #[test]
    fn a_member_is_relinked_once_it_holds_another_link_than_the_one_it_was_asked_over() {
        runtime::Runner::default().start(|context| async move {
            let internet = Internet::default();
            let [(own, _), (member, at)] = [HOME, OTHER_HOME].map(|at| open(at, &internet));
            let here = halo(&context.child("here"), 1, own);
            let there = halo(&context.child("there"), 2, member);
            let member_at = |member: &halo::Halo, at: Option<String>| Seat {
                key: member.me().clone(),
                halo: at,
                https: None,
                validator: true,
            };
            there.seat([member_at(&here, None)]);
            here.seat([member_at(&there, Some(at))]);
            here.linked(there.me()).await;
            let peering = here.peering();
            let member = there.me().clone();
            let over = way_to(&peering, &member);
            assert!(over.is_some());
            relinked(peering.clone(), member.clone(), None).await;
            let held = relinked(peering.clone(), member.clone(), over.clone());
            assert!(futures::poll!(Box::pin(held)).is_pending());
            let before_it = over.map(|way| Way {
                since_ms: way.since_ms - 1,
                ..way
            });
            relinked(peering, member, before_it).await;
        });
    }

    #[test]
    fn a_member_is_asked_again_once_its_later_link_ended_though_the_older_one_stands() {
        runtime::Runner::default().start(|context| async move {
            let internet = Internet::default();
            let (own, at) = open(HOME, &internet);
            let here = halo(&context.child("here"), 1, own);
            let [older, later] = [("older", MEETING), ("later", OTHER_HOME)]
                .map(|(label, public)| halo(&context.child(label), 2, open(public, &internet).0));
            let member = older.me().clone();
            let seated = |key: &PublicKey, at: Option<String>| Seat {
                key: key.clone(),
                halo: at,
                https: None,
                validator: true,
            };
            here.seat([seated(&member, None)]);
            let dir = tempfile::tempdir().unwrap();
            let members = crate::Members::through(&here, dir.path()).unwrap();
            let mut moves = members.moves();
            older.seat([seated(here.me(), Some(at.clone()))]);
            moves.wait_for(|moves| *moves == 1).await.unwrap();
            let over = way_to(&here.peering(), &member);
            let mut changes = here.link_changes(&member);
            later.seat([seated(here.me(), Some(at))]);
            while here.paths(&member).len() < 2 {
                changes.changed().await.unwrap();
            }
            let mut relinked = Box::pin(relinked(here.peering(), member.clone(), over));
            assert!(futures::poll!(&mut relinked).is_pending());
            later.stopped().await;
            relinked.await;
            moves.wait_for(|moves| *moves >= 2).await.unwrap();
            assert_eq!(here.paths(&member).len(), 1);
        });
    }
}
