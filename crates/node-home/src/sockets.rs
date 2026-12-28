//! The sockets a node home serves on. An address a person names, by a flag or in node.toml, is the
//! only one its socket may have: something of theirs may point there, which nothing here can know.
//! Where they name none the node picks a free one and keeps it in node.toml, `picked` saying so:
//! `listen` and `halo`, which other nodes reach, on every address; `http`, which serves plain HTTP,
//! on this computer alone. Whether another program holds a picked port is the system's to say at
//! each start, and where one does the node serves that run on a free one and leaves the file, so
//! the next start asks for the usual one again.

use std::io::{Error as IoError, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket};

use serde::{Deserialize, Deserializer};

use crate::{On as _, Result, Settings, Workspace};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The one address it may have: somebody was told of it, or named it.
    Only(SocketAddr),
    /// The address the node picked for it, which it has unless another program does.
    Usual(SocketAddr),
}

impl<'de> Deserialize<'de> for Place {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        SocketAddr::deserialize(deserializer).map(Place::Only)
    }
}

impl Place {
    pub fn at(self) -> SocketAddr {
        let (Place::Only(at) | Place::Usual(at)) = self;
        at
    }

    pub(crate) fn among(self, picked: &[SocketAddr]) -> Place {
        match picked.contains(&self.at()) {
            true => Place::Usual(self.at()),
            false => self,
        }
    }

    pub(crate) fn usual_at(self) -> Option<SocketAddr> {
        match self {
            Place::Only(_) => None,
            Place::Usual(at) => Some(at),
        }
    }

    pub fn on(self, ip: IpAddr) -> Place {
        match self {
            Place::Only(at) => Place::Only(SocketAddr::new(ip, at.port())),
            Place::Usual(at) => Place::Usual(SocketAddr::new(ip, at.port())),
        }
    }

    pub fn tcp(self) -> std::io::Result<TcpListener> {
        self.bound(TcpListener::bind)
    }

    pub fn udp(self) -> std::io::Result<UdpSocket> {
        self.bound(UdpSocket::bind)
    }

    fn bound<T>(self, bind: impl Fn(SocketAddr) -> std::io::Result<T>) -> std::io::Result<T> {
        match (self, bind(self.at())) {
            (Place::Usual(at), Err(error)) if is_another_programs(&error) => {
                bind(SocketAddr::new(at.ip(), 0))
            }
            (_, bound) => bound,
        }
    }

    /// The usual address of `key` where this run serves at `now` instead, which the log says.
    pub fn missed(self, key: &str, now: SocketAddr) -> Option<SocketAddr> {
        let Place::Usual(usual) = self else {
            return None;
        };
        let has_it = usual.port() == 0 || usual.port() == now.port();
        if has_it {
            return None;
        }
        tracing::warn!(
            target: "ducktape::node",
            event = "socket_missed",
            key,
            %usual,
            %now,
            "another program had the port this node usually serves on, so this run serves on another; the next start asks for it again"
        );
        Some(usual)
    }
}

/// Windows calls a port it set aside for another program forbidden, not in use.
fn is_another_programs(error: &IoError) -> bool {
    match error.kind() {
        ErrorKind::AddrInUse => true,
        ErrorKind::PermissionDenied => cfg!(windows),
        _ => false,
    }
}

pub fn settle_sockets(workspace: &Workspace, flags: &Settings) -> Result<(Place, Place)> {
    let kept = workspace.settings()?;
    let mut picks = Vec::new();
    let mut settled = |key, named: Option<Place>, free: &dyn Fn() -> Result<SocketAddr>| {
        if let Some(named) = named {
            return Ok(named);
        }
        let at = free()?;
        picks.push((key, at));
        Ok::<Place, crate::Error>(Place::Usual(at))
    };
    let everywhere = || free_tcp(Ipv4Addr::UNSPECIFIED);
    let here = || free_tcp(Ipv4Addr::LOCALHOST);
    settled("listen", flags.listen.or(kept.listen), &everywhere)?;
    let http = settled("http", flags.http.or(kept.http), &here)?;
    let halo = settled("halo", flags.halo.or(kept.halo), &free_udp)?;
    workspace.keep_picked(&picks)?;
    Ok((http, halo))
}

fn free_tcp(ip: Ipv4Addr) -> Result<SocketAddr> {
    TcpListener::bind((ip, 0))
        .and_then(|bound| bound.local_addr())
        .on(format!("a free TCP port on {ip}"))
}

fn free_udp() -> Result<SocketAddr> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|bound| bound.local_addr())
        .on("a free UDP port on 0.0.0.0")
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};

    use super::{Place, settle_sockets};
    use crate::{Settings, Workspace};

    #[test]
    fn a_node_named_no_sockets_is_reached_on_every_address_and_serves_http_on_its_own_computer() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let settled = settle_sockets(&workspace, &Settings::default()).unwrap();
        let kept = workspace.settings().unwrap();
        let [listen, http, halo] = [kept.listen, kept.http, kept.halo].map(Option::unwrap);
        assert_eq!(listen.at().ip(), Ipv4Addr::UNSPECIFIED);
        assert_eq!(halo.at().ip(), Ipv4Addr::UNSPECIFIED);
        assert_eq!(http.at().ip(), Ipv4Addr::LOCALHOST);
        assert!([listen, http, halo].iter().all(|it| it.at().port() != 0));
        assert_eq!(settled, (http, halo));
        settle_sockets(&workspace, &Settings::default()).unwrap();
        assert_eq!(workspace.settings().unwrap(), kept);
    }

    #[test]
    fn a_node_keeps_the_listen_address_its_file_names() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        std::fs::write(workspace.settings_file(), "listen = \"127.0.0.1:9000\"\n").unwrap();
        settle_sockets(&workspace, &Settings::default()).unwrap();
        let named: SocketAddr = "127.0.0.1:9000".parse().unwrap();
        assert_eq!(
            workspace.settings().unwrap().listen,
            Some(Place::Only(named))
        );
    }

    #[test]
    fn an_address_a_person_writes_over_a_picked_one_is_theirs_and_one_they_take_out_is_picked_anew()
    {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let settled = || settle_sockets(&workspace, &Settings::default()).unwrap();
        let (http, halo) = settled();
        let line = |at: SocketAddr| format!("http = \"{at}\"\n");
        let written_over = |line: String, with: &str| {
            let text = std::fs::read_to_string(workspace.settings_file()).unwrap();
            assert!(text.contains(&line), "{text}");
            std::fs::write(workspace.settings_file(), text.replacen(&line, with, 1)).unwrap();
        };
        let theirs: SocketAddr = "127.0.0.1:8844".parse().unwrap();
        written_over(line(http.at()), &line(theirs));
        assert_eq!(settled(), (Place::Only(theirs), halo));
        written_over(line(theirs), "");
        let (anew, still) = settled();
        assert!(matches!(anew, Place::Usual(_)), "{anew:?}");
        assert_eq!(still, halo);
        assert_eq!(settled(), (anew, halo));
        assert_eq!(workspace.settings().unwrap().picked.len(), 3);
    }

    #[test]
    fn a_node_whose_usual_ports_another_program_holds_serves_that_run_on_free_ones() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let another_programs = (
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
            UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap(),
        );
        let usual = [
            ("http", another_programs.0.local_addr().unwrap()),
            ("halo", another_programs.1.local_addr().unwrap()),
        ];
        workspace.keep_picked(&usual).unwrap();
        let settled = || settle_sockets(&workspace, &Settings::default()).unwrap();
        let (http, halo) = settled();
        let kept = workspace.settings().unwrap();
        assert_eq!(settled(), (http, halo));
        let http_now = http.tcp().unwrap().local_addr().unwrap();
        let halo_now = halo.udp().unwrap().local_addr().unwrap();
        assert_eq!(http_now.ip(), http.at().ip());
        assert_eq!(halo_now.ip(), halo.at().ip());
        assert_eq!(http.missed("http", http_now), Some(http.at()));
        assert_eq!(halo.missed("halo", halo_now), Some(halo.at()));
        assert_eq!(workspace.settings().unwrap(), kept);
    }

    #[test]
    fn each_start_asks_for_the_usual_port_first_and_only_a_taken_one_is_left() {
        let at: SocketAddr = "127.0.0.1:9000".parse().unwrap();
        let start = |place: Place, said: Option<ErrorKind>| {
            place.bound(|asked| match (asked == at, said) {
                (true, Some(refused)) => Err(refused.into()),
                _ => Ok(asked),
            })
        };
        let free = SocketAddr::new(at.ip(), 0);
        let taken = Some(ErrorKind::AddrInUse);
        assert_eq!(start(Place::Usual(at), None).unwrap(), at);
        assert_eq!(start(Place::Usual(at), taken).unwrap(), free);
        assert_eq!(Place::Usual(at).missed("http", at), None);
        let gone = start(Place::Usual(at), Some(ErrorKind::AddrNotAvailable));
        assert_eq!(gone.unwrap_err().kind(), ErrorKind::AddrNotAvailable);
        let flag = start(Place::Only(at), taken);
        assert_eq!(flag.unwrap_err().kind(), ErrorKind::AddrInUse);
    }
}
