//! How a node whose state does not open gets it again: a halo of its own links to the members it
//! last knew, and each is asked in turn until one gives a state the node can take. Once none gives
//! one as new as the node was, it takes an older one its own finalized blocks lead on from.
use std::time::Duration;

use chain_frame::finalized::OwnBlocks;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use consensus::Finalized;
use halo::{Halo, Seat};
use halo_node::Kept;
use statesync::{Exchange, Joined};

use crate::known::{Known, Network};
use crate::run::HaloConfig;
use crate::source::Source;
use crate::{Context, Descriptor, Error, Result, Workspace};

pub(crate) async fn rejoined<E: Context>(
    context: &E,
    workspace: &Workspace,
    descriptor: &Descriptor,
    config: &HaloConfig,
    socket: &std::net::UdpSocket,
    known: &Known,
    own: Option<&Finalized<E>>,
) -> Result<Joined<E>> {
    let identity = workspace.identity()?;
    let me = identity.public_key();
    let joined_at = crate::run::kept_source(workspace)?;
    let seats = asked(known.network(), joined_at.as_ref());
    let members = seats.iter().filter(|seat| seat.key != me).count();
    let halo = linking(context, workspace, config, socket, seats)?;
    tabled(&halo, known.network(), joined_at.as_ref()).await;
    let mut joining = Joining {
        context: context.child("rejoin"),
        workspace,
        descriptor,
        source: Source::of(&halo, workspace, identity.clone())?,
        identity,
        own: None,
    };
    let mut joined = Box::pin(given_by_one(&joining, members)).await;
    joining.own = own.filter(|_| joined.is_err());
    if joining.own.is_some() {
        joined = Box::pin(given_by_one(&joining, members)).await;
    }
    drop(joining);
    halo.stopped().await;
    joined
}

/// Whoever may give the node its state, one of them at a time.
trait Givers: Sync {
    type Given: Send;

    fn ask(&self) -> impl Future<Output = Result<Self::Given>> + Send;

    fn turn(&self) -> impl Future<Output = ()> + Send;
}

struct Joining<'a, E: Context> {
    context: E,
    workspace: &'a Workspace,
    descriptor: &'a Descriptor,
    source: Source,
    identity: PrivateKey,
    own: Option<&'a Finalized<E>>,
}

impl<E: Context> Givers for Joining<'_, E> {
    type Given = Joined<E>;

    async fn ask(&self) -> Result<Joined<E>> {
        let network = self.descriptor.id();
        let source = self.source.clone();
        let joined = crate::retain::joining(source, &self.identity, &network, |source| {
            Box::pin(statesync::rejoin(
                self.context.child("member"),
                &self.descriptor.network,
                self.workspace.dir(),
                network.clone(),
                Duration::from_millis(self.descriptor.block_time_ms),
                source,
                self.own.map(|own| own as &dyn OwnBlocks),
            ))
        });
        Ok(joined.await?)
    }

    async fn turn(&self) {
        self.source.turn().await;
    }
}

fn linking<E: Context>(
    context: &E,
    workspace: &Workspace,
    config: &HaloConfig,
    socket: &std::net::UdpSocket,
    seats: Vec<Seat>,
) -> Result<Halo> {
    let halo = Halo::start(
        &context.child("rejoin_halo"),
        workspace.identity()?,
        config.on(socket.try_clone()?, None, None),
    )
    .map_err(|error| Error::Address(format!("--halo {:?}: {error}", socket.local_addr())))?;
    halo.seat(seats);
    halo.coordinate(seating::coordinator_seats(&crate::run::listed_before(
        workspace,
    )));
    Ok(halo)
}

pub(crate) async fn tabled(halo: &Halo, known: Option<&Network>, joined_at: Option<&Kept>) {
    let lanes = match (known, joined_at) {
        (Some(network), _) => network.lanes.clone(),
        (None, Some(Kept::Member(member))) => halo_node::lanes_told_by(halo, member).await,
        (None, Some(Kept::Address(_)) | None) => return,
    };
    halo.plane().lanes(lanes);
}

fn asked(known: Option<&Network>, joined_at: Option<&Kept>) -> Vec<Seat> {
    let mut seats = known.map(Network::seats).unwrap_or_default();
    let Some(Kept::Member(joined_at)) = joined_at else {
        return seats;
    };
    let unseated = seats.iter().all(|seat| seat.key != *joined_at);
    if unseated {
        seats.push(Seat {
            key: joined_at.clone(),
            halo: None,
            https: None,
            validator: false,
        });
    }
    seats
}

async fn given_by_one<G: Givers>(givers: &G, members: usize) -> Result<G::Given> {
    let mut asked = 0;
    loop {
        let error = match givers.ask().await {
            Ok(given) => return Ok(given),
            Err(error) => error,
        };
        asked += 1;
        let every_member_asked = asked >= members;
        if every_member_asked {
            return Err(error);
        }
        tracing::warn!(
            target: "ducktape::node",
            event = "member_unjoined",
            asked,
            members,
            %error,
            "a member did not give the node a state it can take; it asks the next member"
        );
        givers.turn().await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Members {
        gives: usize,
        asks: AtomicUsize,
        turns: AtomicUsize,
    }

    impl Givers for Members {
        type Given = usize;

        async fn ask(&self) -> Result<usize> {
            let ask = self.asks.fetch_add(1, Ordering::SeqCst) + 1;
            match ask == self.gives {
                true => Ok(ask),
                false => Err(Error::Closed),
            }
        }

        async fn turn(&self) {
            self.turns.fetch_add(1, Ordering::SeqCst);
        }
    }

    async fn given(members: usize, gives: usize) -> (Result<usize>, usize) {
        let givers = Members {
            gives,
            asks: AtomicUsize::new(0),
            turns: AtomicUsize::new(0),
        };
        let given = given_by_one(&givers, members).await;
        (given, givers.turns.into_inner())
    }

    #[test]
    fn a_member_an_access_text_named_is_sought_though_the_node_kept_nothing_of_its_network() {
        let key = |seed| commonware_cryptography::ed25519::PrivateKey::from_seed(seed).public_key();
        let keys = |known: Option<&Network>, joined_at| {
            let seats = asked(known, joined_at).into_iter();
            seats.map(|seat| seat.key).collect::<Vec<_>>()
        };
        let member = Kept::Member(key(2));
        assert_eq!(keys(None, Some(&member)), [key(2)]);
        let address = Kept::Address("http://a.example".into());
        assert!(keys(None, Some(&address)).is_empty());
        let known = Network::of(
            light::Trust {
                network: "pond".into(),
                epoch_length: 4,
                epoch: 3,
                validators: Vec::new(),
            },
            &[Seat {
                key: key(2),
                halo: Some("198.51.100.2:9100".into()),
                https: None,
                validator: true,
            }],
            Vec::new(),
        );
        assert_eq!(keys(Some(&known), Some(&member)), [key(2)]);
        assert_eq!(asked(Some(&known), None), known.seats());
    }

    #[tokio::test]
    async fn a_node_goes_on_to_the_next_member_until_one_gives_its_state() {
        let (given, turns) = given(3, 2).await;
        assert_eq!(given.unwrap(), 2);
        assert_eq!(turns, 1);
    }

    #[tokio::test]
    async fn a_node_no_member_gives_a_state_tells_why_the_last_one_did_not() {
        let (refused, turns) = given(3, 9).await;
        assert!(matches!(refused, Err(Error::Closed)));
        assert_eq!(turns, 2);
        let (alone, turns) = given(0, 9).await;
        assert!(alone.is_err());
        assert_eq!(turns, 0);
    }
}
