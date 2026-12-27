use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use abi::kernel::validators::Member;
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_p2p::authenticated::lookup::{Config, Declared, Network, Oracle, Receiver, Sender};
use commonware_p2p::{Address, AddressableManager as _, AddressableTrackedPeers, Ingress};
use commonware_runtime::{Handle, Quota};
use commonware_utils::ordered::Map;
use commonware_utils::{NZU32, NZUsize, hostname};
use consensus::channel::{BACKFILL, BROADCAST, CERTIFICATE, LISTS, NAMES, RELAY, RESOLVER, VOTE};
use consensus::{EngineChannels, MarshalLanes};

use crate::handshake;
use crate::link::{Linked, Port};
use crate::transport::{self, Bridges, Meeting, OverHalo};
use crate::{Context, Result};

/// How many plain messages wait for one link: as many as a channel takes at once. Past them one is
/// lost, as it is to a member with no link.
const MAILBOX: usize = 1_024;

const ROOM: usize = 16;

pub const PING_FREQUENCY: Duration = Duration::from_secs(5);

pub const LINK_TIMEOUT: Duration = Duration::from_secs(20);

/// What a member may say on one channel at once. On a stated channel that is the room it has here,
/// and it has a message's room again once this node is done with that message: one that says more
/// waits for its own messages there, and nobody's votes do. On a plain channel it is also what this
/// node reads of the member in a second, and past it all the member says waits, its votes too. So
/// each channel takes what an honest member says of a block a second while its link stands still for
/// as long as one may (`LINK_TIMEOUT`), and no more of what is dear to hold or to answer.
const fn at_once(messages: u32) -> Quota {
    Quota::per_second(NZU32!(messages))
}

/// An operation each. Over a round trip of 0.3 s, across the world, this many carry 3,400 a second.
pub(crate) const RELAYED: Quota = at_once(1_024);

/// Which of a member's frames a quorum holds. It puts all it has to name in one message, and what
/// comes while this many are on their way goes in the next.
const NAMED: Quota = at_once(64);

/// A member says three things of a block here at most, and one of them asks for as much as a block.
const LISTED: Quota = at_once(64);

/// The marshal asks for 64 blocks at a time, and half of what is at once here is for asking.
const BACKFILLED: Quota = at_once(128);

/// Certificates a member missed, asked for a view at a time: a few kilobytes each. Half of this many
/// are asked of each member at once where it was away for long.
const RESOLVED: Quota = at_once(1_024);

/// Three votes a view, or as many certificates, and those of every view the members passed over
/// while a link stood still. They are small, and the first false one ends its member's link.
const VOTED: Quota = at_once(1_024);

/// A whole block a view, for a member that reads no lists.
const BROADCASTED: Quota = at_once(64);

/// Members that come through a tunnel, a proxy or halo all come from this computer's own address,
/// and so does every stranger that takes the same way. So an address has room for a whole network
/// to come back at once beside a crowd of strangers. A stranger costs this node little: a key it
/// does not know is turned away before any signature is checked.
const HANDSHAKES: u32 = 1_024;

/// As many as begin before the first of them runs out of time, so that those who say nothing are
/// never what keeps a member out.
const HANDSHAKES_AT_ONCE: u32 = HANDSHAKES * HANDSHAKE_TIMEOUT.as_secs() as u32;

/// Six round trips across the world, which a bridge that opens a websocket over tls first takes.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// How soon a member is dialed again. One that restarts is missed for as long.
const REDIAL: Duration = Duration::from_secs(1);

/// How long a member that said something false is kept away. A computer that flipped one bit is back
/// for the next blocks, and one that lies is heard once a minute.
const BLOCKED: Duration = Duration::from_secs(60);

pub type Outbound<E> = Sender<PublicKey, Linked<E>>;

/// The two channels of the frame relay: the frames, and the names of those a quorum holds.
pub struct Relaying<T> {
    pub frames: T,
    pub names: T,
}

pub type RelayLanes<E> = (Relaying<Outbound<E>>, Relaying<Receiver<PublicKey>>);

pub type Started<E> = (
    Mesh<E>,
    Tracker,
    MarshalLanes<Outbound<E>, Receiver<PublicKey>>,
    EngineChannels<Outbound<E>, Receiver<PublicKey>>,
    RelayLanes<E>,
);

pub struct Mesh<E: Context> {
    oracle: Oracle<PublicKey>,
    declared: Declared<PublicKey>,
    running: Handle<()>,
    _runtime: std::marker::PhantomData<fn() -> E>,
}

impl<E: Context> Drop for Mesh<E> {
    fn drop(&mut self) {
        self.running.abort();
    }
}

impl<E: Context> Mesh<E> {
    pub fn start(
        context: E,
        identity: PrivateKey,
        namespace: &[u8],
        port: Port,
        members: usize,
        halo: OverHalo,
    ) -> Result<Started<E>> {
        // what the mesh's queues are sized for: this node takes one more place
        // whenever it is not among the members (commonware `peer_set_limit`)
        let peers = NZUsize!(members.max(ROOM) + 1);
        let me = identity.public_key();
        let listen = port.local_addr()?;
        let config = Config {
            handshake: handshake::upgrade(identity, context.child("dates")),
            namespace: namespace.to_vec(),
            listen,
            // every member is dialed at a bridge inside this computer, by its number, and comes from
            // wherever its own way here ends
            allow_private_ips: true,
            allow_dns: false,
            bypass_ip_check: true,
            max_message_size: node::MESSAGE_BYTES,
            max_peers_per_set: peers,
            mailbox_size: NZUsize!(MAILBOX),
            // a write to the socket for each message costs more than the message, and a batch ends
            // at 64 KiB however few it holds
            send_batch_size: NZUsize!(8),
            handshake_timeout: HANDSHAKE_TIMEOUT,
            // connecting to the bridge, which is inside this computer, and then the handshake
            dial_timeout: HANDSHAKE_TIMEOUT * 2,
            peer_connection_cooldown: REDIAL,
            max_concurrent_handshakes: NZU32!(HANDSHAKES_AT_ONCE),
            allowed_handshake_rate_per_ip: at_once(HANDSHAKES),
            allowed_handshake_rate_per_subnet: at_once(HANDSHAKES),
            ping_frequency: PING_FREQUENCY,
            // one dial each, so that all the members are dialed in the time one waits for its next
            dial_frequency: REDIAL.div_f64(peers.get() as f64),
            // only the current epoch's set: nothing reads an older one, and the
            // previous epoch's engine is gone at the switch
            tracked_peer_sets: NZUsize!(1),
            block_duration: BLOCKED,
        };
        let linked = Linked::handing(context, LINK_TIMEOUT, port);
        let (mut network, oracle) = Network::new(linked, config);
        let marshal = MarshalLanes {
            broadcast: network.register(BROADCAST, BROADCASTED),
            lists: network.register_stated(LISTS, LISTED),
            backfill: network.register_stated(BACKFILL, BACKFILLED),
        };
        let engine = EngineChannels {
            vote: network.register(VOTE, VOTED),
            certificate: network.register(CERTIFICATE, VOTED),
            resolver: network.register_stated(RESOLVER, RESOLVED),
        };
        let (frames, frames_heard) = network.register_stated(RELAY, RELAYED);
        let (names, names_heard) = network.register_stated(NAMES, NAMED);
        let senders = Relaying { frames, names };
        let receivers = Relaying {
            frames: frames_heard,
            names: names_heard,
        };
        let declared = network.declared();
        let running = network.start();
        let tracker = Tracker {
            oracle: oracle.clone(),
            me,
            listen: transport::loopback(listen),
            bridges: Bridges::new(transport::dialer()?, halo),
        };
        let mesh = Mesh {
            oracle,
            declared,
            running,
            _runtime: std::marker::PhantomData,
        };
        Ok((mesh, tracker, marshal, engine, (senders, receivers)))
    }

    pub fn oracle(&self) -> Oracle<PublicKey> {
        self.oracle.clone()
    }

    pub fn declared(&self) -> Declared<PublicKey> {
        self.declared.clone()
    }
}

fn undialed() -> Address {
    Address::Asymmetric {
        ingress: Ingress::Dns {
            host: hostname!("undialed"),
            port: 0,
        },
        egress: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
    }
}

pub struct Tracker {
    oracle: Oracle<PublicKey>,
    me: PublicKey,
    listen: SocketAddr,
    bridges: Bridges,
}

impl Tracker {
    pub fn track(&mut self, epoch: u64, members: &[Member]) {
        let mut kept = HashSet::new();
        let named = members
            .iter()
            .any(|member| member.key == self.me.as_ref() && member.address.is_some());
        let peers: Vec<(PublicKey, Address)> = members
            .iter()
            .filter_map(|member| {
                let key = PublicKey::decode(Copying(member.key.as_slice())).ok()?;
                let address = self
                    .dialed_at(epoch, &key, member, named, &mut kept)
                    .unwrap_or_else(undialed);
                Some((key, address))
            })
            .collect();
        self.bridges.keep(&kept);
        let _ = self.oracle.track(
            epoch,
            AddressableTrackedPeers::from(Map::from_iter_dedup(peers)),
        );
    }

    fn dialed_at(
        &mut self,
        epoch: u64,
        key: &PublicKey,
        member: &Member,
        named: bool,
        kept: &mut HashSet<Meeting>,
    ) -> Option<Address> {
        if *key == self.me {
            return Some(Address::Symmetric(self.listen));
        }
        let meeting = match member.address.as_deref().map(str::parse) {
            Some(Ok(endpoint)) => Meeting::At(endpoint),
            Some(Err(error)) => {
                tracing::warn!(
                    target: "ducktape::mesh",
                    epoch,
                    reason = "member_address_unparsable",
                    %error,
                    "a member of the epoch is not dialed; it is accepted when it dials"
                );
                return None;
            }
            None if named => return None,
            None => Meeting::OverHalo(key.clone()),
        };
        let local = match self.bridges.local(&meeting) {
            Ok(local) => local,
            Err(error) => {
                tracing::warn!(
                    target: "ducktape::mesh",
                    epoch,
                    reason = "bridge_unbound",
                    endpoint = %meeting,
                    %error,
                    "a member of the epoch is not dialed; it is accepted when it dials"
                );
                return None;
            }
        };
        kept.insert(meeting);
        Some(Address::Symmetric(local))
    }
}

#[cfg(test)]
mod tests {
    use commonware_p2p::Provider as _;
    use commonware_runtime::{Runner as _, tokio};
    use node::Steady;

    use super::*;

    fn port() -> Port {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        Port::new(listener, std::sync::Arc::default()).0
    }

    fn unlinked() -> OverHalo {
        std::sync::Arc::new(|_| Box::pin(futures::future::pending()))
    }

    fn track_foreign(foreign: u64) {
        tokio::Runner::default().start(|context| async move {
            let port = port();
            let identity = PrivateKey::from_seed(0);
            let (mesh, mut tracker, _, _, _) =
                Mesh::start(Steady::new(context), identity, b"mesh", port, 1, unlinked()).unwrap();
            let members: Vec<Member> = (1..=foreign)
                .map(|seed| Member {
                    key: PrivateKey::from_seed(seed).public_key().as_ref().to_vec(),
                    address: Some(format!("tcp://localhost:{}", 9_000 + seed)),
                    halo: format!("localhost:{}", 9_000 + seed),
                })
                .collect();
            tracker.track(0, &members);
            let tracked = mesh.oracle().peer_set(0).await.unwrap();
            assert_eq!(tracked.primary.len() as u64, foreign);
        });
    }

    #[test]
    fn an_epoch_past_what_the_mesh_was_sized_for_is_tracked() {
        track_foreign(ROOM as u64);
        track_foreign(4 * ROOM as u64);
    }

    #[test]
    fn a_member_without_an_address_is_a_primary_peer() {
        tokio::Runner::default().start(|context| async move {
            let port = port();
            let (mesh, mut tracker, _, _, _) = Mesh::start(
                Steady::new(context),
                PrivateKey::from_seed(0),
                b"mesh",
                port,
                1,
                unlinked(),
            )
            .unwrap();
            let undialed = PrivateKey::from_seed(1).public_key();
            tracker.track(
                0,
                &[Member {
                    key: undialed.as_ref().to_vec(),
                    address: None,
                    halo: "localhost:1".into(),
                }],
            );
            let tracked = mesh.oracle().peer_set(0).await.unwrap();
            assert!(tracked.primary.position(&undialed).is_some(), "{tracked:?}");
        });
    }

    #[test]
    fn two_members_meet_over_halo_only_where_neither_names_an_address() {
        tokio::Runner::default().start(|context| async move {
            let port = port();
            let me = PrivateKey::from_seed(0);
            let (_mesh, mut tracker, _, _, _) = Mesh::start(
                Steady::new(context),
                me.clone(),
                b"mesh",
                port,
                2,
                unlinked(),
            )
            .unwrap();
            let member = |key: &PrivateKey, address: Option<&str>| Member {
                key: key.public_key().as_ref().to_vec(),
                address: address.map(str::to_owned),
                halo: String::new(),
            };
            let other = PrivateKey::from_seed(1);
            tracker.track(0, &[member(&me, None), member(&other, None)]);
            assert!(
                tracker
                    .bridges
                    .holds(&Meeting::OverHalo(other.public_key()))
            );
            let reached = "tcp://a.example.org:9000";
            tracker.track(1, &[member(&me, Some(reached)), member(&other, None)]);
            assert!(
                !tracker
                    .bridges
                    .holds(&Meeting::OverHalo(other.public_key()))
            );
            tracker.track(2, &[member(&me, None), member(&other, Some(reached))]);
            assert!(
                !tracker
                    .bridges
                    .holds(&Meeting::OverHalo(other.public_key()))
            );
            assert!(
                tracker
                    .bridges
                    .holds(&Meeting::At(reached.parse().unwrap()))
            );
        });
    }
}
