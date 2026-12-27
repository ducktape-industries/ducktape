//! A runtime's context over a disk of a test's own. The test says what its disk does, as the storage
//! of the two together, and everything else is the context's.
use std::future::Future;
use std::time::{Duration, SystemTime};

use commonware_runtime::signal::Signal;
use commonware_runtime::telemetry::metrics::{Metric, Registered};
use commonware_runtime::{Clock, Error, Handle, Metrics, Name, Spawner, Supervisor};

pub struct Over<E, D> {
    pub context: E,
    pub disk: D,
}

impl<E: Supervisor, D: Clone + Send + Sync + 'static> Supervisor for Over<E, D> {
    fn name(&self) -> Name {
        self.context.name()
    }

    fn child(&self, label: &'static str) -> Self {
        Over {
            context: self.context.child(label),
            disk: self.disk.clone(),
        }
    }

    fn with_attribute(self, key: &'static str, value: impl std::fmt::Display) -> Self {
        Over {
            context: self.context.with_attribute(key, value),
            disk: self.disk,
        }
    }
}

impl<E: Spawner, D: Clone + Send + Sync + 'static> Spawner for Over<E, D> {
    fn shared(self, blocking: bool) -> Self {
        Over {
            context: self.context.shared(blocking),
            disk: self.disk,
        }
    }

    fn dedicated(self) -> Self {
        Over {
            context: self.context.dedicated(),
            disk: self.disk,
        }
    }

    fn spawn<F, Fut, T>(self, f: F) -> Handle<T>
    where
        F: FnOnce(Self) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let disk = self.disk;
        self.context.spawn(move |context| f(Over { context, disk }))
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

impl<E: Metrics, D: Clone + Send + Sync + 'static> Metrics for Over<E, D> {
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

impl<E: Clock, D: Clone + Send + Sync + 'static> governor::clock::Clock for Over<E, D> {
    type Instant = SystemTime;

    fn now(&self) -> SystemTime {
        self.context.current()
    }
}

impl<E: Clock, D: Clone + Send + Sync + 'static> governor::clock::ReasonablyRealtime
    for Over<E, D>
{
}

impl<E: Clock, D: Clone + Send + Sync + 'static> Clock for Over<E, D> {
    fn current(&self) -> SystemTime {
        self.context.current()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send + 'static + use<E, D> {
        self.context.sleep(duration)
    }

    fn sleep_until(
        &self,
        deadline: SystemTime,
    ) -> impl Future<Output = ()> + Send + 'static + use<E, D> {
        self.context.sleep_until(deadline)
    }
}
