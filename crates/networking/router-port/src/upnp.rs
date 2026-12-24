//! A port asked for by UPnP, of the internet gateway device a home router is to its network.

use std::net::SocketAddr;

use igd_next::aio::Gateway;
use igd_next::aio::tokio::{Tokio, search_gateway};
use igd_next::{AddPortError, PortMappingProtocol, SearchOptions};

use crate::here::Here;
use crate::{By, Held, LEASE, NAMED, Shut};

const UDP: PortMappingProtocol = PortMappingProtocol::UDP;

pub(crate) struct Mapping {
    router: Gateway<Tokio>,
    inside: SocketAddr,
    outside: u16,
}

pub(crate) async fn opened(here: &Here, port: u16) -> Result<Held, Shut> {
    let mut search = SearchOptions::default();
    search.bind_addr = SocketAddr::new(here.own.into(), 0);
    search.broadcast_address = here.upnp;
    search.allowed_gateway_ips = vec![here.upnp.ip()];
    let found = search_gateway(search).await;
    let router = found.map_err(|error| Shut::unheard(error.to_string()))?;
    let mapping = Mapping {
        router,
        inside: SocketAddr::new(here.own.into(), port),
        outside: port,
    };
    mapping.held().await
}

fn said(error: impl std::error::Error) -> Shut {
    Shut::said(format!("UPnP: {error}"))
}

impl Mapping {
    pub(crate) async fn held(mut self) -> Result<Held, Shut> {
        let lease = u32::try_from(LEASE.as_secs()).unwrap_or(u32::MAX);
        self.outside = match self.mapped(lease).await {
            Err(AddPortError::OnlyPermanentLeasesSupported) => {
                self.mapped(0).await.map_err(said)?;
                self.outside
            }
            Err(AddPortError::PortInUse) => {
                let any = self.router.add_any_port(UDP, self.inside, lease, NAMED);
                any.await.map_err(said)?
            }
            mapped => {
                mapped.map_err(said)?;
                self.outside
            }
        };
        let outside = self.router.get_external_ip().await.map_err(said);
        let ip = match outside {
            Ok(ip) => ip,
            Err(shut) => {
                let _ = self.dropped().await;
                return Err(shut);
            }
        };
        Ok(Held {
            at: SocketAddr::new(ip, self.outside),
            by: By::Upnp(self),
            lease: LEASE,
        })
    }

    async fn mapped(&self, lease: u32) -> Result<(), AddPortError> {
        let router = &self.router;
        let mapped = router.add_port(UDP, self.outside, self.inside, lease, NAMED);
        mapped.await
    }

    pub(crate) async fn dropped(self) -> Result<(), Shut> {
        let dropped = self.router.remove_port(UDP, self.outside).await;
        dropped.map_err(said)
    }
}
