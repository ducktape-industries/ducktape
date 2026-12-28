// The door beside the node's halo socket as the node opens it: the port it asks its router for, unless
// `router_port = false`, and what a client reads of both (`/v1/halo/door`).

use std::net::{IpAddr, SocketAddr};

use abi::open::Later;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use router_port::{Nonce, RouterPort, Standing};
use tokio::sync::watch;

use crate::wire::{HaloDoor, OnRouter};

const ASKING_NAMESPACE: &[u8] = b"ducktape:router-port";

pub(crate) struct Beside {
    port: u16,
    asks: Option<watch::Sender<Option<SocketAddr>>>,
}

pub(crate) struct Told {
    port: u16,
    router: Option<watch::Receiver<Standing>>,
}

pub(crate) fn opened(
    main: SocketAddr,
    ask_router: bool,
) -> std::io::Result<Option<(halo::Door, Beside)>> {
    let Some(socket) = halo::door::beside(main)? else {
        return Ok(None);
    };
    let port = socket.local_addr()?.port();
    let (opening, opened) = watch::channel(None);
    let door = halo::Door {
        opened: Some(opened),
        ..socket.into()
    };
    let asks = ask_router.then_some(opening);
    Ok(Some((door, Beside { port, asks })))
}

impl Beside {
    pub(crate) fn asked(
        self,
        identity: &PrivateKey,
        outside: watch::Receiver<Vec<IpAddr>>,
    ) -> (Told, Option<RouterPort>) {
        let Beside { port, asks } = self;
        let nonce = nonce(identity, port);
        let asked = asks.map(|opening| RouterPort::asked(port, nonce, opening, outside));
        let router = asked.as_ref().map(RouterPort::standing);
        (Told { port, router }, asked)
    }
}

fn nonce(identity: &PrivateKey, port: u16) -> Nonce {
    let signed = identity.sign(ASKING_NAMESPACE, &port.to_be_bytes());
    let signed: &[u8] = signed.as_ref();
    std::array::from_fn(|at| signed[at])
}

impl Told {
    pub(crate) async fn settled(&self) -> HaloDoor {
        if let Some(router) = &self.router {
            let answered = |now: &Standing| !matches!(now, Standing::Asking);
            let _ = router.clone().wait_for(answered).await;
        }
        self.now()
    }

    pub(crate) fn now(&self) -> HaloDoor {
        let router = match &self.router {
            Some(router) => on_router(&router.borrow()),
            None => OnRouter::Unasked,
        };
        HaloDoor {
            port: self.port,
            router: router.into(),
            kept_from_beside: Later(routes::kept_from_beside()),
        }
    }
}

fn on_router(standing: &Standing) -> OnRouter {
    match standing {
        Standing::Asking => OnRouter::Asking,
        Standing::Unneeded => OnRouter::Unneeded,
        Standing::Open { at } => OnRouter::Open { port: at.port() },
        Standing::Behind { .. } => OnRouter::Behind,
        Standing::Refused { why } => OnRouter::Refused { why: why.clone() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_that_asks_no_router_says_the_port_a_person_may_open_by_hand() {
        let main = SocketAddr::from(([0, 0, 0, 0], 0));
        let (door, beside) = opened(main, false).unwrap().unwrap();
        let identity = PrivateKey::from_seed(1);
        let (told, port) = beside.asked(&identity, watch::channel(Vec::new()).1);
        assert!(port.is_none());
        let said = told.now();
        assert_ne!(said.port, 0);
        assert_eq!(said.router.read(), Some(OnRouter::Unasked));
        assert_eq!(*door.opened.unwrap().borrow(), None);
    }

    #[test]
    fn a_node_asks_its_router_as_itself_at_each_start_and_no_other_does() {
        let [node, another] = [1, 2].map(PrivateKey::from_seed);
        assert_eq!(nonce(&node, 50060), nonce(&node, 50060));
        assert_ne!(nonce(&node, 50060), nonce(&another, 50060));
    }

    #[test]
    fn a_node_says_what_its_router_answered() {
        let (says, router) = watch::channel(Standing::Asking);
        let told = Told {
            port: 50060,
            router: Some(router),
        };
        let answered = || told.now().router.read().unwrap();
        assert_eq!(answered(), OnRouter::Asking);
        let at = SocketAddr::from(([203, 0, 113, 7], 40001));
        says.send_replace(Standing::Open { at });
        assert_eq!(answered(), OnRouter::Open { port: 40001 });
        let why = "UPnP: no router answered".to_owned();
        says.send_replace(Standing::Refused { why: why.clone() });
        assert_eq!(answered(), OnRouter::Refused { why });
    }

    #[tokio::test]
    async fn a_settled_answer_waits_for_the_routers() {
        let (says, router) = watch::channel(Standing::Asking);
        let told = Told {
            port: 50060,
            router: Some(router),
        };
        let mut settled = std::pin::pin!(told.settled());
        assert!(futures::poll!(settled.as_mut()).is_pending());
        says.send_replace(Standing::Unneeded);
        let door = settled.await;
        assert_eq!(door.router.read(), Some(OnRouter::Unneeded));
        let none = Told {
            port: 50060,
            router: None,
        };
        let door = none.settled().await;
        assert_eq!(door.router.read(), Some(OnRouter::Unasked));
    }
}
