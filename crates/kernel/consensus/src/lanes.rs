//! The lanes an epoch's engine speaks on. That of its votes is open from the start of the epoch before,
//! so a proposal made before this node enters the epoch waits for its engine; the others open with the
//! engine. That the network is ahead is told of every message, whether or not a lane keeps it.
use std::num::NonZeroUsize;

use commonware_p2p::utils::mux::{Builder as _, MuxHandle, Muxer, SubReceiver, SubSender, parse};
use commonware_p2p::{Channel, Message, Receiver, Sender};
use commonware_runtime::{Handle, Spawner};
use commonware_utils::channel::mpsc;
use futures::stream::{BoxStream, select, select_all, unfold};
use futures::{Stream, StreamExt as _};

pub struct MarshalLanes<S, R> {
    pub broadcast: (S, R),
    pub lists: (S, R),
    pub backfill: (S, R),
}

pub struct EngineChannels<S, R> {
    pub vote: (S, R),
    pub certificate: (S, R),
    pub resolver: (S, R),
}

pub(crate) struct EngineLanes<S, R, B> {
    pub vote: (S, R),
    pub certificate: (S, R),
    pub resolver: (S, R),
    pub blocker: B,
}

pub struct EngineMux<S: Sender, R: Receiver, B> {
    pub(crate) lanes: Lanes<S, R, B>,
    pub(crate) heard: Heard<R::PublicKey>,
}

impl<S: Sender, R: Receiver<PublicKey = S::PublicKey>, B: Clone> EngineMux<S, R, B> {
    pub fn start<E: Spawner>(
        context: E,
        channels: EngineChannels<S, R>,
        blocker: B,
    ) -> EngineMux<S, R, B> {
        let (vote, vote_handle, vote_heard) = telling_mux(context.child("vote"), channels.vote);
        let (certificate, certificate_handle, certificate_heard) =
            mux(context.child("certificate"), channels.certificate);
        let (resolver, resolver_handle, resolver_heard) =
            mux(context.child("resolver"), channels.resolver);
        EngineMux {
            lanes: Lanes {
                vote,
                certificate,
                resolver,
                blocker,
                votes_ahead: None,
                muxers: [vote_handle, certificate_handle, resolver_handle],
            },
            heard: Heard {
                votes: vote_heard,
                unkept: [certificate_heard, resolver_heard],
            },
        }
    }
}

struct VotesAhead<S: Sender> {
    epoch: u64,
    lane: (SubSender<S>, SubReceiver<S::PublicKey>),
}

pub(crate) struct Lanes<S: Sender, R: Receiver, B> {
    vote: MuxHandle<S>,
    certificate: MuxHandle<S>,
    resolver: MuxHandle<S>,
    blocker: B,
    votes_ahead: Option<VotesAhead<S>>,
    muxers: [Handle<Result<(), R::Error>>; 3],
}

impl<S: Sender, R: Receiver, B> Drop for Lanes<S, R, B> {
    fn drop(&mut self) {
        for muxer in &self.muxers {
            muxer.abort();
        }
    }
}

impl<S: Sender, R: Receiver<PublicKey = S::PublicKey>, B: Clone> Lanes<S, R, B> {
    pub(crate) async fn register(
        &mut self,
        epoch: u64,
    ) -> EngineLanes<SubSender<S>, SubReceiver<S::PublicKey>, B> {
        let ahead = self.votes_ahead.take();
        let vote = match ahead.filter(|ahead| ahead.epoch == epoch) {
            Some(ahead) => ahead.lane,
            None => subchannel(&mut self.vote, epoch).await,
        };
        let next = epoch + 1;
        self.votes_ahead = Some(VotesAhead {
            epoch: next,
            lane: subchannel(&mut self.vote, next).await,
        });
        EngineLanes {
            vote,
            certificate: subchannel(&mut self.certificate, epoch).await,
            resolver: subchannel(&mut self.resolver, epoch).await,
            blocker: self.blocker.clone(),
        }
    }

    pub(crate) fn leave(&mut self) {
        self.votes_ahead = None;
    }
}

type Unrouted<P> = mpsc::Receiver<(Channel, Message<P>)>;

/// Whom this node hears in which epoch: in every vote, and in what no lane keeps of the rest.
pub(crate) struct Heard<P> {
    votes: mpsc::Receiver<(Channel, P)>,
    unkept: [Unrouted<P>; 2],
}

impl<P: Send + 'static> Heard<P> {
    pub(crate) fn into_stream(self) -> impl Stream<Item = (u64, P)> + Send + Unpin {
        let unkept = select_all(self.unkept.map(stream));
        select(
            stream(self.votes),
            unkept.map(|(epoch, (peer, _))| (epoch, peer)),
        )
    }
}

fn stream<T: Send + 'static>(queue: mpsc::Receiver<T>) -> BoxStream<'static, T> {
    unfold(queue, |mut queue| async move {
        let next = queue.recv().await?;
        Some((next, queue))
    })
    .boxed()
}

/// A channel that tells whom it hears in which epoch before its message goes to a lane.
#[derive(Debug)]
struct Telling<R: Receiver> {
    channel: R,
    heard: mpsc::Sender<(Channel, R::PublicKey)>,
}

impl<R: Receiver> Receiver for Telling<R> {
    type Error = R::Error;
    type PublicKey = R::PublicKey;

    async fn recv(&mut self) -> Result<Message<R::PublicKey>, R::Error> {
        let (peer, bytes) = self.channel.recv().await?;
        if let Ok((epoch, _)) = parse(bytes.clone()) {
            let _ = self.heard.try_send((epoch, peer.clone()));
        }
        Ok((peer, bytes))
    }

    fn capacity(&self) -> NonZeroUsize {
        self.channel.capacity()
    }
}

type Muxing<R> = Handle<Result<(), <R as Receiver>::Error>>;
type Demux<S, R, H> = (MuxHandle<S>, Muxing<R>, mpsc::Receiver<H>);
type InEpoch<P> = (Channel, P);

fn telling_mux<E: Spawner, S: Sender, R: Receiver<PublicKey = S::PublicKey>>(
    context: E,
    (sender, channel): (S, R),
) -> Demux<S, R, InEpoch<R::PublicKey>> {
    let (heard, told) = mpsc::channel(channel.capacity().get());
    let (muxer, handle) = Muxer::new(context, sender, Telling { channel, heard });
    (handle, muxer.start(), told)
}

fn mux<E: Spawner, S: Sender, R: Receiver<PublicKey = S::PublicKey>>(
    context: E,
    (sender, receiver): (S, R),
) -> Demux<S, R, InEpoch<Message<R::PublicKey>>> {
    let (muxer, handle, heard) = Muxer::builder(context, sender, receiver)
        .with_backup()
        .build();
    (handle, muxer.start(), heard)
}

async fn subchannel<S: Sender>(
    mux: &mut MuxHandle<S>,
    epoch: u64,
) -> (SubSender<S>, SubReceiver<S::PublicKey>) {
    mux.register(epoch)
        .await
        .expect("an epoch's lanes register once")
}

pub mod channel {
    pub const BROADCAST: u64 = 0;
    pub const BACKFILL: u64 = 1;
    pub const VOTE: u64 = 2;
    pub const CERTIFICATE: u64 = 3;
    pub const RESOLVER: u64 = 4;
    pub const RELAY: u64 = 5;
    pub const LISTS: u64 = 6;
    pub const NAMES: u64 = 7;
}

#[cfg(feature = "sim")]
pub use sim::SimMesh;

#[cfg(feature = "sim")]
mod sim {
    use commonware_cryptography::ed25519::PublicKey;
    use commonware_p2p::simulated::{Control, Manager, Oracle, Receiver, Sender};
    use commonware_runtime::{Clock, Quota};

    use super::channel::{BACKFILL, BROADCAST, CERTIFICATE, LISTS, RESOLVER, VOTE};
    use super::{EngineChannels, MarshalLanes};

    pub struct SimMesh<E: Clock> {
        oracle: Oracle<PublicKey, E>,
        me: PublicKey,
        quota: Quota,
    }

    impl<E: Clock> SimMesh<E> {
        pub fn new(oracle: Oracle<PublicKey, E>, me: PublicKey, quota: Quota) -> SimMesh<E> {
            SimMesh { oracle, me, quota }
        }

        pub fn me(&self) -> &PublicKey {
            &self.me
        }

        pub fn provider(&self) -> Manager<PublicKey, E> {
            self.oracle.manager()
        }

        pub fn blocker(&self) -> Control<PublicKey, E> {
            self.oracle.control(self.me.clone())
        }

        pub async fn marshal_lanes(
            &self,
        ) -> MarshalLanes<Sender<PublicKey, E>, Receiver<PublicKey>> {
            MarshalLanes {
                broadcast: self.register(BROADCAST).await,
                lists: self.register(LISTS).await,
                backfill: self.register(BACKFILL).await,
            }
        }

        pub async fn engine_channels(
            &self,
        ) -> EngineChannels<Sender<PublicKey, E>, Receiver<PublicKey>> {
            EngineChannels {
                vote: self.register(VOTE).await,
                certificate: self.register(CERTIFICATE).await,
                resolver: self.register(RESOLVER).await,
            }
        }

        async fn register(&self, channel: u64) -> (Sender<PublicKey, E>, Receiver<PublicKey>) {
            self.oracle
                .control(self.me.clone())
                .register(channel, self.quota)
                .await
                .expect("a sim channel registers once")
        }
    }
}
