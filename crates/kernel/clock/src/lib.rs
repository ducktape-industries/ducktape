//! The two clocks a node reads, each asked for by name, and the runtime `Context` that has both. A wait,
//! a deadline and a span are read on the context's own `Clock`, which `Steady` keeps from ever going back.
//! A date, which a block or another computer compares, is read with `Dates`, as the computer has it now.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use commonware_runtime::signal::Signal;
use commonware_runtime::telemetry::metrics::{Metric, Registered};
use commonware_runtime::{
    BlobVersion, Clock, Error, Handle, Metrics, Name, Network, Resolver, SinkOf, Spawner, Storage,
    StreamOf, Supervisor, deterministic, tokio,
};
use governor::clock::{Clock as GovernorClock, ReasonablyRealtime};
use rand_core::{CryptoRng, TryCryptoRng, TryRng};

pub trait Context:
    Spawner + Clock + Dates + Storage + Metrics + CryptoRng + Send + Sync + 'static
{
}

impl<E> Context for E where
    E: Spawner + Clock + Dates + Storage + Metrics + CryptoRng + Send + Sync + 'static
{
}

pub trait Dates {
    fn date(&self) -> SystemTime;

    fn date_ms(&self) -> u64 {
        let since_epoch = self.date().duration_since(UNIX_EPOCH).unwrap_or_default();
        since_epoch.as_millis() as u64
    }
}

impl Dates for deterministic::Context {
    fn date(&self) -> SystemTime {
        self.current()
    }
}

struct Clocks {
    from: SystemTime,
    elapsed: Box<dyn Fn() -> Duration + Send + Sync>,
    wall: Box<dyn Fn() -> SystemTime + Send + Sync>,
}

pub struct Steady<E> {
    context: E,
    clocks: Arc<Clocks>,
}

impl Steady<tokio::Context> {
    pub fn new(context: tokio::Context) -> Steady<tokio::Context> {
        let started = Instant::now();
        Steady::over(context, move || started.elapsed(), SystemTime::now)
    }
}

impl<E> Steady<E> {
    pub fn over(
        context: E,
        elapsed: impl Fn() -> Duration + Send + Sync + 'static,
        wall: impl Fn() -> SystemTime + Send + Sync + 'static,
    ) -> Steady<E> {
        let clocks = Clocks {
            from: wall(),
            elapsed: Box::new(elapsed),
            wall: Box::new(wall),
        };
        Steady {
            context,
            clocks: Arc::new(clocks),
        }
    }

    fn map(self, f: impl FnOnce(E) -> E) -> Steady<E> {
        Steady {
            context: f(self.context),
            clocks: self.clocks,
        }
    }
}

impl<E> Dates for Steady<E> {
    fn date(&self) -> SystemTime {
        (self.clocks.wall)()
    }
}

impl<E: Clock> Clock for Steady<E> {
    fn current(&self) -> SystemTime {
        self.clocks.from + (self.clocks.elapsed)()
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

impl<E: Clock> GovernorClock for Steady<E> {
    type Instant = SystemTime;

    fn now(&self) -> SystemTime {
        self.current()
    }
}

impl<E: Clock> ReasonablyRealtime for Steady<E> {}

impl<E: Supervisor> Supervisor for Steady<E> {
    fn name(&self) -> Name {
        self.context.name()
    }

    fn child(&self, label: &'static str) -> Self {
        Steady {
            context: self.context.child(label),
            clocks: self.clocks.clone(),
        }
    }

    fn with_attribute(self, key: &'static str, value: impl std::fmt::Display) -> Self {
        self.map(|context| context.with_attribute(key, value))
    }
}

impl<E: Spawner> Spawner for Steady<E> {
    fn shared(self, blocking: bool) -> Self {
        self.map(|context| context.shared(blocking))
    }

    fn dedicated(self) -> Self {
        self.map(Spawner::dedicated)
    }

    fn spawn<F, Fut, T>(self, f: F) -> Handle<T>
    where
        F: FnOnce(Self) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let clocks = self.clocks;
        self.context
            .spawn(move |context| f(Steady { context, clocks }))
    }

    fn stop(
        self,
        value: i32,
        timeout: Option<Duration>,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        self.context.stop(value, timeout)
    }

    fn stopped(&self) -> Signal {
        self.context.stopped()
    }
}

impl<E: Metrics> Metrics for Steady<E> {
    fn register<N: Into<String>, H: Into<String>, M: Metric>(
        &self,
        name: N,
        help: H,
        metric: M,
    ) -> Registered<M> {
        self.context.register(name, help, metric)
    }

    fn encode(&self) -> String {
        self.context.encode()
    }
}

impl<E: Storage> Storage for Steady<E> {
    type Blob = E::Blob;

    fn open_versioned(
        &self,
        partition: &str,
        name: &[u8],
        versions: RangeInclusive<BlobVersion>,
    ) -> impl Future<Output = Result<(Self::Blob, u64, BlobVersion), Error>> + Send {
        self.context.open_versioned(partition, name, versions)
    }

    fn open_unsynced(
        &self,
        partition: &str,
        name: &[u8],
        versions: RangeInclusive<BlobVersion>,
    ) -> impl Future<Output = Result<(Self::Blob, u64, BlobVersion), Error>> + Send {
        self.context.open_unsynced(partition, name, versions)
    }

    fn remove(
        &self,
        partition: &str,
        name: Option<&[u8]>,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        self.context.remove(partition, name)
    }

    fn remove_many(
        &self,
        partition: &str,
        names: &[Vec<u8>],
    ) -> impl Future<Output = Result<(), Error>> + Send {
        self.context.remove_many(partition, names)
    }

    fn scan(&self, partition: &str) -> impl Future<Output = Result<Vec<Vec<u8>>, Error>> + Send {
        self.context.scan(partition)
    }
}

impl<E: Network> Network for Steady<E> {
    type Listener = E::Listener;

    fn bind(
        &self,
        socket: SocketAddr,
    ) -> impl Future<Output = Result<Self::Listener, Error>> + Send {
        self.context.bind(socket)
    }

    fn dial(
        &self,
        socket: SocketAddr,
    ) -> impl Future<Output = Result<(SinkOf<Self>, StreamOf<Self>), Error>> + Send {
        self.context.dial(socket)
    }
}

impl<E: Resolver> Resolver for Steady<E> {
    fn resolve(&self, host: &str) -> impl Future<Output = Result<Vec<IpAddr>, Error>> + Send {
        self.context.resolve(host)
    }
}

impl<E: TryRng> TryRng for Steady<E> {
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

impl<E: TryCryptoRng> TryCryptoRng for Steady<E> {}

#[cfg(test)]
mod tests;
