//! The internet past this computer and the network it stands in: which addresses are there, for what a
//! placement asks over HTTP, and a network of a command's own that leads nowhere else, which hears of each
//! address this computer comes to have while the command runs through a FIFO its keeper holds open.
#[cfg(test)]
pub(crate) mod tests;

use std::collections::BTreeSet;
#[cfg(target_os = "linux")]
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
#[cfg(target_os = "linux")]
use std::net::SocketAddrV4;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::ExitCode;
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use super::asks::fifo;

pub(crate) const VERB: &str = "beyond";
/// Where a kept command that runs led beyond this computer hears of a further address of it.
pub(crate) const FURTHER: &str = "further";

#[derive(Debug, thiserror::Error)]
#[error("{0} has no public address outside this computer's own network")]
struct NotBeyond(String);

/// The addresses this computer holds, asked of the system each time.
type Held = fn() -> io::Result<Vec<Ipv4Addr>>;

/// The addresses this computer is seen at from outside: its router's, where one stands before it.
type SeenAt = Arc<dyn Fn() -> Vec<IpAddr> + Send + Sync>;

/// The internet past this computer and the network it stands in, told by the addresses the computer
/// holds and those it is seen at.
#[derive(Clone)]
pub(crate) struct Beyond {
    held: Held,
    seen_at: SeenAt,
}

impl Beyond {
    pub(crate) fn new(held: Held, seen_at: SeenAt) -> Beyond {
        Beyond { held, seen_at }
    }

    pub(crate) fn of(peering: halo::Peering) -> Beyond {
        let seen_at = Arc::new(move || peering.seen_by_coordinators());
        Beyond::new(routes::held, seen_at)
    }

    /// The public IPv4 addresses that are none of the internet past this computer: those it holds, and
    /// those it is seen at.
    pub(crate) fn here(&self) -> io::Result<Vec<Ipv4Addr>> {
        let seen = (self.seen_at)().into_iter().map(|ip| ip.to_canonical());
        let seen = seen.filter_map(|ip| match ip {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        });
        let here = (self.held)()?.into_iter().chain(seen);
        let public: BTreeSet<Ipv4Addr> = here.filter(|ip| public_v4(*ip)).collect();
        Ok(public.into_iter().collect())
    }

    pub(crate) fn holds(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        let carried = carried_v4(ip).map(IpAddr::V4);
        let mut ends = std::iter::once(ip).chain(carried);
        ends.all(|ip| public(ip) && !self.is_here(ip))
    }

    fn is_here(&self, ip: IpAddr) -> bool {
        let any: IpAddr = match ip {
            IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
            IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
        };
        let left_from = routes::leaves(any, SocketAddr::new(ip, DISCARD));
        let on_this_network = left_from.is_some_and(|own| one_network(own, ip));
        on_this_network || (self.seen_at)().contains(&ip)
    }
}

impl Resolve for Beyond {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let beyond = self.clone();
        Box::pin(async move {
            let found = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let there: Vec<SocketAddr> = found.filter(|at| beyond.holds(at.ip())).collect();
            if there.is_empty() {
                return Err(Box::new(NotBeyond(host)) as Box<dyn std::error::Error + Send + Sync>);
            }
            let addresses: Addrs = Box::new(there.into_iter());
            Ok(addresses)
        })
    }
}

const DISCARD: u16 = 9;
#[cfg(target_os = "linux")]
const NAMES: u16 = 53;
const AZURE_HOST: routes::Range = (Ipv4Addr::new(168, 63, 129, 16), 32);
const IBM_CLOUD_SERVICES: routes::Range = (Ipv4Addr::new(161, 26, 0, 0), 16);
const IBM_CLOUD_PRIVATE_ENDPOINTS: routes::Range = (Ipv4Addr::new(166, 8, 0, 0), 14);
/// The IPv4 addresses the internet leads nowhere with, or that each network gives out itself.
const UNROUTED: [routes::Range; 17] = [
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
    AZURE_HOST,
    IBM_CLOUD_SERVICES,
    IBM_CLOUD_PRIVATE_ENDPOINTS,
];
const SIX_TO_FOUR: u16 = 0x2002;
const TEREDO: [u16; 2] = [0x2001, 0];
const NAT64: [u16; 6] = [0x64, 0xff9b, 0, 0, 0, 0];

fn carried_v4(ip: IpAddr) -> Option<Ipv4Addr> {
    let IpAddr::V6(ip) = ip else {
        return None;
    };
    let parts = ip.segments();
    let [first, second, third, .., seventh, eighth] = parts;
    let (high, low) = match first {
        SIX_TO_FOUR => (second, third),
        _ if parts.starts_with(&TEREDO) => (!seventh, !eighth),
        _ if parts.starts_with(&NAT64) => (seventh, eighth),
        _ => return None,
    };
    Some(Ipv4Addr::from_bits(u32::from(high) << 16 | u32::from(low)))
}

fn one_network(own: IpAddr, ip: IpAddr) -> bool {
    match (own, ip) {
        (IpAddr::V6(own), IpAddr::V6(ip)) => own.segments()[..4] == ip.segments()[..4],
        _ => own == ip,
    }
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let begins = |(first, bits): (Ipv4Addr, u8)| {
        let rest = 32 - u32::from(bits);
        ip.to_bits() >> rest == first.to_bits() >> rest
    };
    !UNROUTED.into_iter().any(begins)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let parts = ip.segments();
    let given_out = parts[0] & 0xe000 == 0x2000;
    given_out || parts.starts_with(&NAT64)
}

pub(crate) fn made(folder: &Path) -> io::Result<()> {
    fifo(&folder.join(FURTHER))
}

/// The keeper's hold on it, by which an address told before the command's network listens is still read.
pub(crate) fn heard_while_running(folder: &Path) -> io::Result<Option<File>> {
    let held = File::options()
        .read(true)
        .write(true)
        .open(folder.join(FURTHER));
    match held {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        held => held.map(Some),
    }
}

/// Closes `here` to the command kept in `folder`, where it runs led beyond this computer. It fails where
/// why they are not known stands in their place.
pub(crate) fn closed(folder: &Path, here: &io::Result<Vec<Ipv4Addr>>) -> Result<(), String> {
    let further = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(folder.join(FURTHER));
    let mut further = match further {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::ENXIO) => return Ok(()),
        opened => opened.map_err(|error| error.to_string())?,
    };
    let here = here.as_ref().map_err(ToString::to_string)?;
    let said: Vec<u8> = here.iter().flat_map(Ipv4Addr::octets).collect();
    (further.write_all(&said)).map_err(|error| error.to_string())
}

/// What `halo beyond` leads a network with: the addresses only the halo knows are none of the internet
/// past its computer, the name servers and the place its owner approved, reached though they are none, the
/// ports, and where the halo writes each further address, which stays closed from then on.
#[cfg(target_os = "linux")]
pub struct Leading {
    pub here: Vec<Ipv4Addr>,
    pub names: Vec<Ipv4Addr>,
    pub ports: Vec<u16>,
    pub place: Option<SocketAddrV4>,
    pub further: Option<PathBuf>,
}

#[cfg(target_os = "linux")]
fn ways(
    here: Vec<Ipv4Addr>,
    names: Vec<Ipv4Addr>,
    ports: Vec<u16>,
    place: Option<SocketAddrV4>,
) -> routes::Ways {
    let here = here.into_iter().map(|ip| (ip, Ipv4Addr::BITS as u8));
    let names = names.into_iter().map(|ip| (ip, NAMES));
    let place = place.map(|place| (*place.ip(), place.port()));
    routes::Ways {
        closed: UNROUTED.into_iter().chain(here).collect(),
        let_through: names.chain(place).collect(),
        ports: ports.into_iter().collect(),
    }
}

/// Leads the network this process is in to the internet past its computer alone and runs `command` there,
/// answering its exit code. It stays its parent, for the command itself may set nothing of that network,
/// and both end once a further address can no longer be closed or, its keeper gone, heard of.
#[cfg(target_os = "linux")]
pub fn led_beyond(leading: Leading, command: &[OsString]) -> Result<ExitCode, String> {
    use rustix::process::{Signal, set_parent_process_death_signal};
    let (program, args) = command.split_first().ok_or("beyond names no command")?;
    let Leading {
        here,
        names,
        ports,
        place,
        further,
    } = leading;
    let unled = |error: io::Error| format!("this network is not led past its computer: {error}");
    set_parent_process_death_signal(Some(Signal::KILL)).map_err(|errno| unled(errno.into()))?;
    routes::lead(&ways(here, names, ports, place)).map_err(unled)?;
    if let Some(further) = further {
        let further = File::open(further).map_err(unled)?;
        std::thread::spawn(move || {
            let error = closed_as_told(further);
            eprintln!("halo: a further address of this computer is not closed: {error}");
            std::process::exit(1)
        });
    }
    let ran = std::process::Command::new(program).args(args).status();
    let unstarted = |error| format!("{} does not start: {error}", program.to_string_lossy());
    ran.map(code_of).map_err(unstarted)
}

#[cfg(target_os = "linux")]
fn closed_as_told(mut further: impl io::Read) -> io::Error {
    let mut ip = [0; 4];
    loop {
        let closed = further.read_exact(&mut ip);
        if let Err(error) = closed.and_then(|()| routes::close(ip.into())) {
            return error;
        }
    }
}

/// A command a signal ended answers as a shell says it.
#[cfg(target_os = "linux")]
fn code_of(status: std::process::ExitStatus) -> ExitCode {
    use std::os::unix::process::ExitStatusExt as _;
    let code = status.code().or(status.signal().map(|signal| 128 + signal));
    let code = code.and_then(|code| u8::try_from(code).ok());
    code.map_or(ExitCode::FAILURE, ExitCode::from)
}
