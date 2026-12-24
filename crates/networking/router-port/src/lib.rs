//! One UDP port that the router of this computer's network opens to it, so the internet reaches it there:
//! asked for by UPnP, else by PCP or NAT-PMP, renewed while its lease runs, asked for again on another
//! network or at another outside address, and given back at the end. A router that opens none changes nothing else.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

mod here;
mod pcp;
mod upnp;

use here::Here;

const LEASE: Duration = Duration::from_secs(7200);

const NAMED: &str = "ducktape";

/// What a router that speaks PCP tells the one that asked for a port from any other by. The same at each
/// start, so a node that was killed is given its own port again, and told to nobody else.
pub type Nonce = [u8; 12];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Asking,
    /// This computer has an address of the internet's own, so no router stands before it.
    Unneeded,
    Open {
        at: SocketAddr,
    },
    /// The router is itself behind another one, so a port of its own leads nowhere from outside.
    Behind {
        outside: IpAddr,
    },
    Refused {
        why: String,
    },
}

/// A port asked of the router for as long as this is held.
pub struct RouterPort {
    standing: watch::Receiver<Standing>,
    stop: oneshot::Sender<()>,
    keeping: JoinHandle<()>,
}

impl RouterPort {
    pub fn asked(
        port: u16,
        nonce: Nonce,
        opening: watch::Sender<Option<SocketAddr>>,
        outside: watch::Receiver<Vec<IpAddr>>,
    ) -> RouterPort {
        let around = Around {
            moves: routes::moves(),
            here: || Here::now().boxed(),
            outside,
        };
        RouterPort::keeping(port, nonce, opening, around)
    }

    fn keeping<F>(
        port: u16,
        nonce: Nonce,
        opening: watch::Sender<Option<SocketAddr>>,
        around: Around<F>,
    ) -> RouterPort
    where
        F: Fn() -> BoxFuture<'static, Option<Here>> + Send + Sync + 'static,
    {
        let (said, standing) = watch::channel(Standing::Asking);
        let (stop, stopped) = oneshot::channel();
        let telling = Telling { said, opening };
        let keeping = tokio::spawn(kept(port, nonce, around, telling, stopped));
        RouterPort {
            standing,
            stop,
            keeping,
        }
    }

    pub fn standing(&self) -> watch::Receiver<Standing> {
        self.standing.clone()
    }

    pub async fn given_back(self) {
        let _ = self.stop.send(());
        let _ = self.keeping.await;
    }
}

/// What is told of where this computer is: each change of its routes, what they make of it, and the
/// addresses it is seen at from outside.
struct Around<F> {
    moves: routes::Moves,
    here: F,
    outside: watch::Receiver<Vec<IpAddr>>,
}

struct Telling {
    said: watch::Sender<Standing>,
    opening: watch::Sender<Option<SocketAddr>>,
}

impl Telling {
    fn say(&self, now: Standing) {
        let at = match &now {
            Standing::Open { at } => Some(*at),
            _ => None,
        };
        let told = self.said.send_if_modified(|said| {
            let moved = *said != now;
            said.clone_from(&now);
            moved
        });
        self.opening.send_if_modified(|opened| {
            let moved = *opened != at;
            *opened = at;
            moved
        });
        if !told {
            return;
        }
        match &now {
            Standing::Open { at } => {
                tracing::info!(target: "ducktape::halo", event = "router_port_open", %at, "the router opened a port to this node, where devices it knows reach it from outside");
            }
            Standing::Behind { outside } => {
                tracing::info!(target: "ducktape::halo", event = "router_port_behind", %outside, "the router is itself behind another one, so it took the port back; devices reach the node as they would have");
            }
            Standing::Refused { why } => {
                tracing::info!(target: "ducktape::halo", event = "router_port_refused", %why, "the router opened no port to this node; devices reach it as they would have");
            }
            Standing::Asking | Standing::Unneeded => {}
        }
    }
}

/// A port a router opened, by the way it was asked.
struct Held {
    by: By,
    at: SocketAddr,
    lease: Duration,
}

enum By {
    Upnp(upnp::Mapping),
    Pcp(pcp::Mapping),
}

impl Held {
    async fn renewed(self) -> Result<Held, Shut> {
        let renewed = match self.by {
            By::Upnp(mapping) => mapping.held().await,
            By::Pcp(mapping) => mapping.renewed().await,
        };
        renewed?.led_outside().await
    }

    async fn led_outside(self) -> Result<Held, Shut> {
        let outside = self.at.ip();
        if routes::public(outside) {
            return Ok(self);
        }
        self.given_back().await;
        Err(match outside.is_unspecified() {
            true => Shut::said("the router has no address outside yet"),
            false => Shut {
                standing: Standing::Behind { outside },
                by_router: true,
            },
        })
    }

    async fn given_back(self) {
        let gone = match self.by {
            By::Upnp(mapping) => mapping.dropped().await,
            By::Pcp(mapping) => mapping.dropped().await,
        };
        if let Err(Shut { standing, .. }) = gone {
            tracing::info!(target: "ducktape::halo", event = "router_port_left", at = %self.at, ?standing, "the router did not say it took the port back; it ends with its lease");
        }
    }
}

/// Why no port is open. What a router itself said may change once its own address outside does; where
/// none answered, only another network does.
#[derive(Debug, PartialEq, Eq)]
struct Shut {
    standing: Standing,
    by_router: bool,
}

impl Shut {
    fn said(why: impl Into<String>) -> Shut {
        Shut {
            standing: Standing::Refused { why: why.into() },
            by_router: true,
        }
    }

    fn unheard(why: impl Into<String>) -> Shut {
        Shut {
            by_router: false,
            ..Shut::said(why)
        }
    }
}

async fn opened(here: Option<&Here>, port: u16, nonce: Nonce) -> Result<Held, Shut> {
    let Some(here) = here else {
        return Err(Shut::unheard("this computer is on no IPv4 network"));
    };
    if routes::public(here.own.into()) {
        return Err(Shut {
            standing: Standing::Unneeded,
            by_router: false,
        });
    }
    let held = match upnp::opened(here, port).await {
        Err(Shut {
            by_router: false, ..
        }) => pcp::opened(here, port, nonce).await?,
        by_upnp => by_upnp?,
    };
    held.led_outside().await
}

enum Next {
    Stopped,
    Again(Option<Here>),
}

async fn kept<F>(
    port: u16,
    nonce: Nonce,
    mut around: Around<F>,
    telling: Telling,
    mut stopped: oneshot::Receiver<()>,
) where
    F: Fn() -> BoxFuture<'static, Option<Here>>,
{
    let mut at = (around.here)().await;
    loop {
        telling.say(Standing::Asking);
        let seen = around.outside.borrow_and_update().clone();
        let asked = tokio::select! {
            _ = &mut stopped => return,
            asked = opened(at.as_ref(), port, nonce) => asked,
        };
        let next = around
            .stayed(asked, at.as_ref(), &seen, &telling, &mut stopped)
            .await;
        match next {
            Next::Stopped => return,
            Next::Again(now) => at = now,
        }
    }
}

fn outdated(asked: &Result<Held, Shut>, seen_then: &[IpAddr], seen: &[IpAddr]) -> bool {
    let elsewhere = match asked {
        Ok(held) => !seen.contains(&held.at.ip()),
        Err(shut) => shut.by_router && seen != seen_then,
    };
    elsewhere && !seen.is_empty()
}

impl<F> Around<F>
where
    F: Fn() -> BoxFuture<'static, Option<Here>>,
{
    async fn stayed(
        &mut self,
        mut asked: Result<Held, Shut>,
        at: Option<&Here>,
        seen_then: &[IpAddr],
        telling: &Telling,
        stopped: &mut oneshot::Receiver<()>,
    ) -> Next {
        loop {
            telling.say(match &asked {
                Ok(held) => Standing::Open { at: held.at },
                Err(shut) => shut.standing.clone(),
            });
            let half_over = asked.as_ref().ok().map(|held| held.lease / 2);
            let due = half_over.map(|half| Instant::now() + half);
            let renewing = async {
                match due {
                    Some(due) => tokio::time::sleep_until(due).await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(renewing);
            loop {
                tokio::select! {
                    _ = &mut *stopped => {
                        if let Ok(held) = asked {
                            held.given_back().await;
                        }
                        return Next::Stopped;
                    }
                    Some(()) = self.moves.next() => {
                        let now = (self.here)().await;
                        if now.as_ref() != at {
                            return Next::Again(now);
                        }
                    }
                    Ok(()) = self.outside.changed() => {
                        let again = outdated(&asked, seen_then, &self.outside.borrow_and_update());
                        if again {
                            if let Ok(held) = asked {
                                held.given_back().await;
                            }
                            return Next::Again(at.cloned());
                        }
                    }
                    () = &mut renewing => break,
                }
            }
            let Ok(held) = asked else {
                continue;
            };
            asked = held.renewed().await;
            if asked.is_err() {
                return Next::Again((self.here)().await);
            }
        }
    }
}

#[cfg(test)]
mod tests;
