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
use consensus::channel::{BACKFILL, BROADCAST, CERTIFICATE, RELAY, RESOLVER, VOTE};
use consensus::{EngineChannels, MarshalLanes};

use crate::handshake;
use crate::link::Linked;
use crate::transport::{self, Bridges, Meeting, OverHalo};
use crate::{Context, Result};

pub const QUOTA_PER_SECOND: u32 = 1024;
const MAILBOX: usize = 1_000;

const ROOM: usize = 16;

pub const PING_FREQUENCY: Duration = Duration::from_secs(5);

pub const LINK_TIMEOUT: Duration = Duration::from_secs(20);

pub type Outbound<E> = Sender<PublicKey, Linked<E>>;

pub type Lane<E> = (Outbound<E>, Receiver<PublicKey>);

pub type Started<E> = (
    Mesh<E>,
    Tracker,
    MarshalLanes<Outbound<E>, Receiver<PublicKey>>,
    EngineChannels<Outbound<E>, Receiver<PublicKey>>,
    Lane<E>,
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
        listener: std::net::TcpListener,
        members: usize,
        halo: OverHalo,
    ) -> Result<Started<E>> {
        // what the mesh's queues are sized for: this node takes one more place
        // whenever it is not among the members (commonware `peer_set_limit`)
        let peers = NZUsize!(members.max(ROOM) + 1);
        let me = identity.public_key();
        let listen = listener.local_addr()?;
        let mut config = Config::local(
            handshake::upgrade(identity, context.child("dates")),
            namespace,
            listen,
            peers,
            node::MESSAGE_BYTES,
            NZUsize!(MAILBOX),
        );
        config.bypass_ip_check = true;
        config.allow_dns = false;
        config.ping_frequency = PING_FREQUENCY;
        // only the current epoch's set: nothing reads an older one, and the
        // previous epoch's engine is gone at the switch
        config.tracked_peer_sets = NZUsize!(1);
        let linked = Linked::handing(context, LINK_TIMEOUT, listener);
        let (mut network, oracle) = Network::new(linked, config);
        let quota = Quota::per_second(NZU32!(QUOTA_PER_SECOND));
        let marshal = MarshalLanes {
            broadcast: network.register(BROADCAST, quota),
            backfill: network.register_stated(BACKFILL, quota),
        };
        let engine = EngineChannels {
            vote: network.register(VOTE, quota),
            certificate: network.register(CERTIFICATE, quota),
            resolver: network.register_stated(RESOLVER, quota),
        };
        let relay = network.register_stated(RELAY, quota);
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
        Ok((mesh, tracker, marshal, engine, relay))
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

    fn unlinked() -> OverHalo {
        std::sync::Arc::new(|_| Box::pin(futures::future::pending()))
    }

    fn track_foreign(foreign: u64) {
        tokio::Runner::default().start(|context| async move {
            let listen = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let identity = PrivateKey::from_seed(0);
            let (mesh, mut tracker, _, _, _) = Mesh::start(
                Steady::new(context),
                identity,
                b"mesh",
                listen,
                1,
                unlinked(),
            )
            .unwrap();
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
            let listen = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let (mesh, mut tracker, _, _, _) = Mesh::start(
                Steady::new(context),
                PrivateKey::from_seed(0),
                b"mesh",
                listen,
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
            let listen = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let me = PrivateKey::from_seed(0);
            let (_mesh, mut tracker, _, _, _) = Mesh::start(
                Steady::new(context),
                me.clone(),
                b"mesh",
                listen,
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
