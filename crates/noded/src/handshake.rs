//! The mesh's handshake. A peer is known by its key and never refused over its clock, which may be
//! the wrong one of the two. A node older than this rule does compare the stamps with its own clock,
//! so they carry the computer's date and not the clock the mesh keeps its deadlines on.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use commonware_codec::varint::UInt;
use commonware_codec::{EncodeSize as _, FixedSize as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey, Signature};
use commonware_cryptography::handshake::sake::SynAck;
use commonware_cryptography::{ChaCha20Poly1305, transcript::Transcript};
use commonware_runtime::{Clock, Sink, Stream};
use commonware_stream::{Handshake, cups, sake};
use governor::clock::{Clock as GovernorClock, ReasonablyRealtime};
use node::Dates;
use rand_core::{CryptoRng, TryCryptoRng, TryRng};

const ANY_CLOCK: Duration = Duration::from_millis(u64::MAX);

type Told = Arc<dyn Dates + Send + Sync>;

pub(crate) type Upgrade = cups::Cups<Dated, ChaCha20Poly1305>;

/// How long the mesh's answer to a greeting is. It writes more only to a peer it knows, which signed for
/// this very handshake.
pub(crate) fn answer_bytes() -> usize {
    let answer = SynAck::<Signature>::SIZE;
    let length = u32::try_from(answer).expect("a handshake's answer is short");
    UInt(length).encode_size() + answer
}

pub(crate) fn upgrade(signer: PrivateKey, dates: impl Dates + Send + Sync + 'static) -> Upgrade {
    dated(signer, dates, ANY_CLOCK, ANY_CLOCK)
}

fn dated(
    signer: PrivateKey,
    dates: impl Dates + Send + Sync + 'static,
    synchrony_bound: Duration,
    max_handshake_age: Duration,
) -> Upgrade {
    let sake = sake::Sake {
        signer,
        synchrony_bound,
        max_handshake_age,
        version: sake::Version::V0,
    };
    let dates = Arc::new(dates);
    Upgrade::new(Dated { sake, dates }, cups::Version::V0)
}

#[derive(Clone)]
pub(crate) struct Dated {
    sake: sake::Sake<PrivateKey>,
    dates: Told,
}

impl Handshake for Dated {
    type PublicKey = PublicKey;
    type Error = <sake::Sake<PrivateKey> as Handshake>::Error;

    fn public_key(&self) -> PublicKey {
        self.sake.public_key()
    }

    async fn dial<E, I, O>(
        self,
        context: E,
        namespace: &[u8],
        peer: PublicKey,
        stream: &mut I,
        sink: &mut O,
    ) -> Result<Transcript, Self::Error>
    where
        E: Clock + CryptoRng,
        I: Stream,
        O: Sink,
    {
        let dates = self.dates;
        let context = OnDate { context, dates };
        self.sake.dial(context, namespace, peer, stream, sink).await
    }

    async fn listen<E, I, O, B, F>(
        self,
        context: E,
        namespace: &[u8],
        bouncer: B,
        stream: &mut I,
        sink: &mut O,
    ) -> Result<(PublicKey, Transcript), Self::Error>
    where
        E: Clock + CryptoRng,
        I: Stream,
        O: Sink,
        B: FnOnce(PublicKey) -> F + Send,
        F: Future<Output = bool> + Send,
    {
        let dates = self.dates;
        let context = OnDate { context, dates };
        self.sake
            .listen(context, namespace, bouncer, stream, sink)
            .await
    }
}

struct OnDate<E> {
    context: E,
    dates: Told,
}

impl<E: Clock> Clock for OnDate<E> {
    fn current(&self) -> SystemTime {
        self.dates.date()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send + 'static + use<E> {
        self.context.sleep(duration)
    }

    fn sleep_until(
        &self,
        deadline: SystemTime,
    ) -> impl Future<Output = ()> + Send + 'static + use<E> {
        let left = deadline.duration_since(self.current()).unwrap_or_default();
        self.context.sleep(left)
    }
}

impl<E: Clock> GovernorClock for OnDate<E> {
    type Instant = SystemTime;

    fn now(&self) -> SystemTime {
        self.current()
    }
}

impl<E: Clock> ReasonablyRealtime for OnDate<E> {}

impl<E: TryRng> TryRng for OnDate<E> {
    type Error = E::Error;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        self.context.try_next_u32()
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        self.context.try_next_u64()
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Self::Error> {
        self.context.try_fill_bytes(dest)
    }
}

impl<E: TryCryptoRng> TryCryptoRng for OnDate<E> {}

#[cfg(test)]
pub(crate) mod tests;
