//! A port asked for by PCP (RFC 6887) or, of a router that speaks only what came before it, by NAT-PMP
//! (RFC 6886). Which one it speaks is asked first, so that it never opens two.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;

use crate::here::Here;
use crate::{By, Held, LEASE, Nonce, Shut};

const FIRST_WAIT: Duration = Duration::from_millis(250);
const ASKS: u32 = 9;

const LONGEST: usize = 1100;

const WHERE_OUTSIDE: [u8; 2] = [0, 0];

const UDP: u8 = 17;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Speaks {
    Pcp,
    NatPmp { outside: Ipv4Addr },
}

pub(crate) struct Mapping {
    router: UdpSocket,
    own: Ipv4Addr,
    speaks: Speaks,
    nonce: Nonce,
    inside: u16,
    outside: u16,
}

#[derive(Debug, PartialEq, Eq)]
struct Mapped {
    at: SocketAddr,
    lease: Duration,
}

pub(crate) async fn opened(here: &Here, port: u16, nonce: Nonce) -> Result<Held, Shut> {
    let Some(at) = here.pcp else {
        return Err(Shut::unheard("this computer knows no router's address"));
    };
    let router = UdpSocket::bind((here.own, 0)).await.map_err(unheard)?;
    router.connect(at).await.map_err(unheard)?;
    let own = here.own.to_ipv6_mapped().octets();
    let announce = [&[2u8, 0, 0, 0, 0, 0, 0, 0][..], &own].concat();
    let speaks = spoken_by(&router, &[&announce, &WHERE_OUTSIDE]).await?;
    let mapping = Mapping {
        router,
        own: here.own,
        speaks,
        nonce,
        inside: port,
        outside: port,
    };
    mapping.held().await
}

const SILENT: &str = "the router answers neither UPnP nor PCP nor NAT-PMP";

fn unheard(error: std::io::Error) -> Shut {
    match error.kind() {
        std::io::ErrorKind::ConnectionRefused => Shut::unheard(SILENT),
        _ => Shut::unheard(error.to_string()),
    }
}

async fn spoken_by(router: &UdpSocket, asks: &[&[u8]]) -> Result<Speaks, Shut> {
    answered(router, asks, spoken).await
}

async fn answered<T>(
    router: &UdpSocket,
    asks: &[&[u8]],
    read: impl Fn(&[u8]) -> Option<Result<T, Shut>>,
) -> Result<T, Shut> {
    let hearing = async || {
        let mut heard = [0u8; LONGEST];
        loop {
            let len = router.recv(&mut heard).await.map_err(unheard)?;
            if let Some(answer) = read(&heard[..len]) {
                return answer;
            }
        }
    };
    for asked in 0..ASKS {
        for ask in asks {
            router.send(ask).await.map_err(unheard)?;
        }
        let waited = tokio::time::timeout(FIRST_WAIT * 2u32.pow(asked), hearing());
        if let Ok(answer) = waited.await {
            return answer;
        }
    }
    Err(Shut::unheard(SILENT))
}

fn spoken(heard: &[u8]) -> Option<Result<Speaks, Shut>> {
    match heard {
        [2, 0x80, ..] => Some(Ok(Speaks::Pcp)),
        [0, 128, 0, 0, _, _, _, _, a, b, c, d, ..] => {
            let outside = Ipv4Addr::new(*a, *b, *c, *d);
            Some(Ok(Speaks::NatPmp { outside }))
        }
        [0, 128, 0, 1, ..] => None,
        [0, 128, code @ ..] => refused("NAT-PMP", code.get(..2)?),
        _ => None,
    }
}

fn refused<T>(by: &str, code: &[u8]) -> Option<Result<T, Shut>> {
    let code = code
        .iter()
        .fold(0u32, |code, byte| (code << 8) | u32::from(*byte));
    Some(Err(Shut::said(format!("{by}: refused with code {code}"))))
}

fn two(bytes: &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.try_into().ok()?))
}

fn seconds(bytes: &[u8]) -> Option<Duration> {
    let seconds = u32::from_be_bytes(bytes.try_into().ok()?);
    Some(Duration::from_secs(seconds.into()))
}

impl Mapping {
    pub(crate) async fn renewed(mut self) -> Result<Held, Shut> {
        if let Speaks::NatPmp { .. } = self.speaks {
            self.speaks = spoken_by(&self.router, &[&WHERE_OUTSIDE]).await?;
        }
        self.held().await
    }

    async fn held(mut self) -> Result<Held, Shut> {
        let mapped = self.mapped(LEASE).await?;
        if mapped.lease.is_zero() {
            return Err(Shut::said("the router opened a port for no time at all"));
        }
        self.outside = mapped.at.port();
        Ok(Held {
            at: mapped.at,
            by: By::Pcp(self),
            lease: mapped.lease,
        })
    }

    pub(crate) async fn dropped(mut self) -> Result<(), Shut> {
        self.outside = 0;
        self.mapped(Duration::ZERO).await.map(|_| ())
    }

    async fn mapped(&self, lease: Duration) -> Result<Mapped, Shut> {
        let ask = self.ask(lease);
        answered(&self.router, &[&ask], |heard| self.read(heard)).await
    }

    fn ask(&self, lease: Duration) -> Vec<u8> {
        let lease = u32::try_from(lease.as_secs())
            .unwrap_or(u32::MAX)
            .to_be_bytes();
        let ports = [self.inside.to_be_bytes(), self.outside.to_be_bytes()].concat();
        match self.speaks {
            Speaks::Pcp => {
                let own = self.own.to_ipv6_mapped().octets();
                let any = Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets();
                let head = [&[2u8, 1, 0, 0][..], &lease, &own].concat();
                let map = [&self.nonce[..], &[UDP, 0, 0, 0], &ports, &any].concat();
                [head, map].concat()
            }
            Speaks::NatPmp { .. } => [&[0u8, 1, 0, 0][..], &ports, &lease].concat(),
        }
    }

    fn read(&self, heard: &[u8]) -> Option<Result<Mapped, Shut>> {
        let inside = self.inside.to_be_bytes();
        match (self.speaks, heard) {
            (Speaks::Pcp, [2, 0x81, _, code, ..]) => {
                let map = heard.get(24..60)?;
                let ours = map[..12] == self.nonce && map[12] == UDP && map[16..18] == inside;
                if !ours {
                    return None;
                }
                if *code != 0 {
                    return refused("PCP", &[*code]);
                }
                let ip: [u8; 16] = map[20..].try_into().ok()?;
                let mapped = Mapped {
                    at: SocketAddr::new(IpAddr::from(ip).to_canonical(), two(&map[18..20])?),
                    lease: seconds(&heard[4..8])?,
                };
                Some(Ok(mapped))
            }
            (Speaks::NatPmp { .. }, [0, 129, high, low, ..]) if [*high, *low] != [0, 0] => {
                refused("NAT-PMP", &[*high, *low])
            }
            (Speaks::NatPmp { outside }, [0, 129, ..]) => {
                let map = heard.get(8..16)?;
                if map[..2] != inside {
                    return None;
                }
                let mapped = Mapped {
                    at: SocketAddr::new(outside.into(), two(&map[2..4])?),
                    lease: seconds(&map[4..])?,
                };
                Some(Ok(mapped))
            }
            _ => None,
        }
    }
}
