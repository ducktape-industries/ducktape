//! Confinement on Linux: the Landlock ABI the kernel answers, the ruleset and the seccomp filter
//! built from `Rules` in the parent, and the calls a child makes between fork and exec to take
//! them on.
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use crate::{Backend, FLOOR, Net, Refused, Rules};

const CREATE_RULESET_VERSION: libc::c_uint = 1;
const NO_FLAGS: libc::c_uint = 0;
const RULE_PATH_BENEATH: libc::c_uint = 1;
const RULE_NET_PORT: libc::c_uint = 2;
const ON: libc::c_ulong = 1;
const UNUSED: libc::c_ulong = 0;

const EXECUTE: u64 = 1 << 0;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const TRUNCATE: u64 = 1 << 14;
const IOCTL_DEV: u64 = 1 << 15;
const RESOLVE_UNIX: u64 = 1 << 16;
const EVERY_FS_RIGHT_THROUGH_ABI_6: u64 = (1 << 16) - 1;
const RIGHTS_ON_A_FILE: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV;
const READ_RIGHTS: u64 = EXECUTE | READ_FILE | READ_DIR;
const BIND_TCP: u64 = 1 << 0;
const CONNECT_TCP: u64 = 1 << 1;
const BIND_UDP: u64 = 1 << 2;
const CONNECT_SEND_UDP: u64 = 1 << 3;
const NO_NET_RIGHT: u64 = 0;
const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
const SCOPE_SIGNAL: u64 = 1 << 1;

#[cfg(target_arch = "x86_64")]
const NATIVE_ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const NATIVE_ARCH: u32 = 0xC000_00B7;
const X32_SYSCALL_BIT: u32 = 0x4000_0000;
const SYSCALL_NUMBER_AT: u32 = 0;
const ARCH_AT: u32 = 4;
const FAMILY_AT: u32 = 16;
const TYPE_AT: u32 = 24;
const PROTOCOL_AT: u32 = 32;
const LOAD_WORD: u16 = 0x20;
const AND_CONSTANT: u16 = 0x54;
const JUMP_IF_EQUAL: u16 = 0x15;
const JUMP_IF_AT_LEAST: u16 = 0x35;
const RETURN: u16 = 0x06;
const ALLOW: u32 = 0x7fff_0000;
const REFUSE_WITH_EPERM: u32 = 0x0005_0000 | libc::EPERM as u32;
const SOCKET_TYPE_MASK: u32 = 0xf;
const DEFAULT_PROTOCOL: u32 = 0;

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

#[repr(C)]
struct NetPortAttr {
    allowed_access: u64,
    port: u64,
}

#[derive(Clone)]
pub struct Confined {
    ruleset: Arc<OwnedFd>,
    filter: Arc<Vec<libc::sock_filter>>,
}

fn abi() -> Result<u32, Refused> {
    // SAFETY: with no attribute and the version flag the call reads no memory and answers a number.
    let answered = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    };
    let found = u32::try_from(answered).map_err(|_| Refused::Absent(io::Error::last_os_error()))?;
    if found < FLOOR {
        return Err(Refused::BelowFloor { found });
    }
    Ok(found)
}

pub fn backend() -> Result<Backend, Refused> {
    let abi = abi()?;
    seccomp_offered()?;
    Ok(Backend::Landlock { abi })
}

impl Rules {
    pub fn confined(&self) -> Result<Confined, Refused> {
        let found = abi()?;
        seccomp_offered()?;
        let kernel = Kernel {
            holds_udp: found >= crate::UDP_FROM,
            holds_unix: found >= crate::UNIX_FROM,
        };
        let (handled_access_net, filter) = network(&self.net, kernel);
        let handled = RulesetAttr {
            handled_access_fs: handled_fs(kernel),
            handled_access_net,
            scoped: SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL,
        };
        // SAFETY: the attribute is a live RulesetAttr and the size given is its own.
        let made = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &raw const handled,
                std::mem::size_of::<RulesetAttr>(),
                NO_FLAGS,
            )
        };
        let ruleset = owned(made)?;
        for path in &self.read {
            beneath(&ruleset, path, READ_RIGHTS)?;
        }
        for path in &self.write {
            beneath(&ruleset, path, EVERY_FS_RIGHT_THROUGH_ABI_6)?;
        }
        for (port, rights) in reached(&self.net, handled_access_net) {
            connectable(&ruleset, port, rights)?;
        }
        Ok(Confined {
            ruleset: Arc::new(ruleset),
            filter: Arc::new(filter),
        })
    }
}

impl Confined {
    pub fn command(self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        // SAFETY: restrict_self makes only prctl and Landlock calls, all async-signal-safe.
        unsafe {
            command.pre_exec(move || self.restrict_self());
        }
        command
    }

    fn restrict_self(&self) -> io::Result<()> {
        // SAFETY: PR_SET_NO_NEW_PRIVS reads no memory and changes only this thread's flag.
        let no_new_privs =
            unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, ON, UNUSED, UNUSED, UNUSED) };
        if no_new_privs != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the ruleset descriptor stays open for as long as self lives.
        let restricted = unsafe {
            libc::syscall(
                libc::SYS_landlock_restrict_self,
                self.ruleset.as_raw_fd(),
                NO_FLAGS,
            )
        };
        if restricted != 0 {
            return Err(io::Error::last_os_error());
        }
        let program = libc::sock_fprog {
            len: self.filter.len() as libc::c_ushort,
            filter: self.filter.as_ptr().cast_mut(),
        };
        // SAFETY: the program points at self's filter, which the kernel copies before returning.
        let filtered = unsafe {
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &raw const program,
                UNUSED,
                UNUSED,
            )
        };
        if filtered != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn seccomp_offered() -> Result<(), Refused> {
    // SAFETY: PR_GET_SECCOMP reads no memory and answers this thread's mode.
    let mode = unsafe { libc::prctl(libc::PR_GET_SECCOMP, UNUSED, UNUSED, UNUSED, UNUSED) };
    if mode < 0 {
        return Err(Refused::NoSeccomp(io::Error::last_os_error()));
    }
    Ok(())
}

/// What this kernel's Landlock holds a run to beyond ABI 6.
#[derive(Clone, Copy)]
struct Kernel {
    holds_udp: bool,
    holds_unix: bool,
}

/// The sockets a run's seccomp filter lets it make, and whether it may listen.
#[derive(Clone, Copy, Debug)]
struct Sockets {
    inet: Inet,
    listen: bool,
    unix: bool,
}

/// The inet sockets a filter admits.
#[derive(Clone, Copy, Debug)]
enum Inet {
    /// Every inet socket.
    Any,
    /// Stream TCP alone.
    Stream,
    /// Stream TCP and UDP.
    StreamAndDatagram,
}

fn handled_fs(kernel: Kernel) -> u64 {
    if kernel.holds_unix {
        return EVERY_FS_RIGHT_THROUGH_ABI_6 | RESOLVE_UNIX;
    }
    EVERY_FS_RIGHT_THROUGH_ABI_6
}

fn network(net: &Net, kernel: Kernel) -> (u64, Vec<libc::sock_filter>) {
    let unix = kernel.holds_unix;
    match net {
        Net::Ports { listen: true, .. } => {
            let sockets = Sockets {
                inet: Inet::StreamAndDatagram,
                listen: true,
                unix,
            };
            (CONNECT_TCP, filtered(sockets))
        }
        Net::Ports { listen: false, .. } => hosts_network(kernel),
        Net::Own | Net::Host => {
            let sockets = Sockets {
                inet: Inet::Any,
                listen: true,
                unix,
            };
            (NO_NET_RIGHT, filtered(sockets))
        }
    }
}

fn hosts_network(kernel: Kernel) -> (u64, Vec<libc::sock_filter>) {
    let (inet, udp_rights) = if kernel.holds_udp {
        (Inet::StreamAndDatagram, BIND_UDP | CONNECT_SEND_UDP)
    } else {
        (Inet::Stream, NO_NET_RIGHT)
    };
    let sockets = Sockets {
        inet,
        listen: false,
        unix: kernel.holds_unix,
    };
    (BIND_TCP | CONNECT_TCP | udp_rights, filtered(sockets))
}

fn reached(net: &Net, handled: u64) -> Vec<(u16, u64)> {
    let Net::Ports { connect, peers, .. } = net else {
        return Vec::new();
    };
    let to_peers = handled & (CONNECT_TCP | CONNECT_SEND_UDP);
    let connected = connect.iter().map(|port| (*port, CONNECT_TCP));
    let peered = peers.iter().map(|port| (*port, to_peers));
    connected.chain(peered).collect()
}

/// A place in a filter that a jump lands on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// The inet socket's type check.
    Inet,
    /// The TCP protocol check.
    Tcp,
    /// The UDP protocol check.
    Udp,
    /// The return that allows the call.
    Allow,
    /// The return that refuses it with EPERM.
    Refuse,
}

/// Where a filter's jump goes.
#[derive(Clone, Copy)]
enum Go {
    /// On to the next step.
    Next,
    /// To a mark.
    To(Mark),
}

/// One step of a filter, its jumps still named by mark.
#[derive(Clone, Copy)]
enum Step {
    /// Load the word at an offset of the call's data.
    Load(u32),
    /// And the loaded word with a constant.
    And(u32),
    /// Jump one way if the word equals a constant, the other way if not.
    Equal(u32, Go, Go),
    /// Jump one way if the word is at least a constant, the other way if not.
    AtLeast(u32, Go, Go),
    /// Answer the call.
    Return(u32),
}

/// A filter as it is written: its steps, and the step each mark lands on.
#[derive(Default)]
struct Filter {
    steps: Vec<Step>,
    marks: Vec<(Mark, usize)>,
}

impl Filter {
    fn step(&mut self, step: Step) {
        self.steps.push(step);
    }

    fn mark(&mut self, mark: Mark) {
        self.marks.push((mark, self.steps.len()));
    }

    fn assembled(&self) -> Vec<libc::sock_filter> {
        let steps = self.steps.iter().enumerate();
        steps
            .map(|(place, step)| self.assembled_step(place, *step))
            .collect()
    }

    fn assembled_step(&self, place: usize, step: Step) -> libc::sock_filter {
        let made = |code, k, jt, jf| libc::sock_filter { code, jt, jf, k };
        let ahead = |go| self.ahead(place, go);
        match step {
            Step::Load(at) => made(LOAD_WORD, at, 0, 0),
            Step::And(mask) => made(AND_CONSTANT, mask, 0, 0),
            Step::Equal(k, yes, no) => made(JUMP_IF_EQUAL, k, ahead(yes), ahead(no)),
            Step::AtLeast(k, yes, no) => made(JUMP_IF_AT_LEAST, k, ahead(yes), ahead(no)),
            Step::Return(answer) => made(RETURN, answer, 0, 0),
        }
    }

    fn ahead(&self, place: usize, go: Go) -> u8 {
        let Go::To(mark) = go else {
            return 0;
        };
        let landing = self.marks.iter().find(|(named, _)| *named == mark);
        let ahead = landing.and_then(|(_, landing)| landing.checked_sub(place + 1));
        ahead
            .and_then(|ahead| u8::try_from(ahead).ok())
            .expect("a filter jumps forward to a mark it places, fewer than 256 steps on")
    }
}

fn filtered(sockets: Sockets) -> Vec<libc::sock_filter> {
    use Go::{Next, To};
    let mut filter = Filter::default();
    filter.step(Step::Load(ARCH_AT));
    filter.step(Step::Equal(NATIVE_ARCH, Next, To(Mark::Refuse)));
    filter.step(Step::Load(SYSCALL_NUMBER_AT));
    filter.step(Step::AtLeast(X32_SYSCALL_BIT, To(Mark::Refuse), Next));
    let ring = libc::SYS_io_uring_setup as u32;
    filter.step(Step::Equal(ring, To(Mark::Refuse), Next));
    let refuses_listen = !sockets.listen;
    if refuses_listen {
        filter.step(Step::Equal(libc::SYS_listen as u32, To(Mark::Refuse), Next));
    }
    filter.step(Step::Equal(libc::SYS_socket as u32, Next, To(Mark::Allow)));
    filter.step(Step::Load(FAMILY_AT));
    if sockets.unix {
        filter.step(Step::Equal(libc::AF_UNIX as u32, To(Mark::Allow), Next));
    }
    let inet = match sockets.inet {
        Inet::Any => Mark::Allow,
        Inet::Stream | Inet::StreamAndDatagram => Mark::Inet,
    };
    filter.step(Step::Equal(libc::AF_INET as u32, To(inet), Next));
    filter.step(Step::Equal(
        libc::AF_INET6 as u32,
        To(inet),
        To(Mark::Refuse),
    ));
    match sockets.inet {
        Inet::Any => {}
        Inet::Stream => typed(&mut filter, Mark::Refuse),
        Inet::StreamAndDatagram => {
            typed(&mut filter, Mark::Udp);
            protocol(&mut filter, Mark::Udp, libc::IPPROTO_UDP as u32);
        }
    }
    filter.mark(Mark::Allow);
    filter.step(Step::Return(ALLOW));
    filter.mark(Mark::Refuse);
    filter.step(Step::Return(REFUSE_WITH_EPERM));
    filter.assembled()
}

fn typed(filter: &mut Filter, datagram: Mark) {
    use Go::{Next, To};
    filter.mark(Mark::Inet);
    filter.step(Step::Load(TYPE_AT));
    filter.step(Step::And(SOCKET_TYPE_MASK));
    filter.step(Step::Equal(libc::SOCK_STREAM as u32, To(Mark::Tcp), Next));
    let datagram_type = libc::SOCK_DGRAM as u32;
    filter.step(Step::Equal(datagram_type, To(datagram), To(Mark::Refuse)));
    protocol(filter, Mark::Tcp, libc::IPPROTO_TCP as u32);
}

fn protocol(filter: &mut Filter, mark: Mark, named: u32) {
    use Go::{Next, To};
    filter.mark(mark);
    filter.step(Step::Load(PROTOCOL_AT));
    filter.step(Step::Equal(DEFAULT_PROTOCOL, To(Mark::Allow), Next));
    filter.step(Step::Equal(named, To(Mark::Allow), To(Mark::Refuse)));
}

fn owned(answered: libc::c_long) -> Result<OwnedFd, Refused> {
    let fd = i32::try_from(answered)
        .ok()
        .filter(|fd| *fd >= 0)
        .ok_or_else(|| refused("create_ruleset"))?;
    // SAFETY: the kernel just answered this descriptor, and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn beneath(ruleset: &OwnedFd, path: &Path, rights: u64) -> Result<(), Refused> {
    let unopened = |error| Refused::Unopened {
        path: path.to_path_buf(),
        error,
    };
    let opened = File::options()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)
        .map_err(unopened)?;
    let is_folder = opened.metadata().map_err(unopened)?.is_dir();
    let allowed_access = if is_folder {
        rights
    } else {
        rights & RIGHTS_ON_A_FILE
    };
    let rule = PathBeneathAttr {
        allowed_access,
        parent_fd: opened.as_raw_fd(),
    };
    // SAFETY: the rule is a live PathBeneathAttr naming a descriptor open until the call returns.
    let added = unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            RULE_PATH_BENEATH,
            &raw const rule,
            NO_FLAGS,
        )
    };
    checked(added, "add_rule")
}

fn connectable(ruleset: &OwnedFd, port: u16, rights: u64) -> Result<(), Refused> {
    let rule = NetPortAttr {
        allowed_access: rights,
        port: u64::from(port),
    };
    // SAFETY: the rule is a live NetPortAttr.
    let added = unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            RULE_NET_PORT,
            &raw const rule,
            NO_FLAGS,
        )
    };
    checked(added, "add_rule")
}

fn checked(answered: libc::c_long, step: &'static str) -> Result<(), Refused> {
    if answered != 0 {
        return Err(refused(step));
    }
    Ok(())
}

fn refused(step: &'static str) -> Refused {
    Refused::Syscall {
        step,
        error: io::Error::last_os_error(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind::PermissionDenied;
    use std::io::{Read as _, Write as _};
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use std::os::fd::FromRawFd as _;
    use std::os::linux::net::SocketAddrExt as _;
    use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};

    use crate::{Net, Rules};

    fn within<T: Send + 'static>(
        rules: &Rules,
        probe: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let confined = match (rules.confined(), super::abi()) {
            (Ok(confined), Ok(_)) => confined,
            (Err(refused), Err(below)) => {
                assert_eq!(refused.to_string(), below.to_string());
                return None;
            }
            (confined, abi) => panic!("{:?} at {abi:?}", confined.err()),
        };
        let seen = std::thread::spawn(move || {
            confined.restrict_self().unwrap();
            probe()
        });
        Some(seen.join().unwrap())
    }

    fn refusal<T>(made: std::io::Result<T>) -> Option<i32> {
        made.err().and_then(|error| error.raw_os_error())
    }

    #[test]
    fn a_confined_thread_reads_writes_and_connects_only_where_its_rules_say() {
        let root = tempfile::tempdir().unwrap();
        let readable = root.path().join("readable");
        let writable = root.path().join("writable");
        let hidden = root.path().join("hidden");
        for folder in [&readable, &writable, &hidden] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("file"), "words").unwrap();
        }
        let allowed = TcpListener::bind("127.0.0.1:0").unwrap();
        let barred = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let to = allowed.local_addr().unwrap();
        let rules = Rules {
            read: vec![readable.clone()],
            write: vec![writable.clone()],
            net: Net::Ports {
                connect: vec![to.port()],
                peers: Vec::new(),
                listen: false,
            },
        };
        let seen = within(&rules, move || {
            (
                std::fs::read_to_string(readable.join("file")).map_err(|error| error.kind()),
                std::fs::write(readable.join("file"), "x").map_err(|error| error.kind()),
                std::fs::write(writable.join("made"), "x").map_err(|error| error.kind()),
                std::fs::read_to_string(hidden.join("file")).map_err(|error| error.kind()),
                TcpStream::connect(to)
                    .map(drop)
                    .map_err(|error| error.kind()),
                TcpStream::connect(barred)
                    .map(drop)
                    .map_err(|error| error.kind()),
            )
        });
        let Some(seen) = seen else {
            return;
        };
        let expected = (
            Ok("words".to_owned()),
            Err(PermissionDenied),
            Ok(()),
            Err(PermissionDenied),
            Ok(()),
            Err(PermissionDenied),
        );
        assert_eq!(seen, expected);
    }

    #[test]
    fn a_confined_thread_reaches_only_the_unix_sockets_it_makes_and_makes_no_listener_or_io_uring()
    {
        let root = tempfile::tempdir().unwrap();
        let hidden = root.path().join("hidden");
        let own = root.path().join("own");
        for folder in [&hidden, &own] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let named = hidden.join("s.sock");
        let _listening = UnixListener::bind(&named).unwrap();
        let abstract_name = format!("sandbox-test-{}", std::process::id());
        let address = SocketAddr::from_abstract_name(abstract_name.as_bytes()).unwrap();
        let _abstract_listening = UnixListener::bind_addr(&address).unwrap();
        let rules = Rules {
            read: Vec::new(),
            write: vec![own.clone()],
            net: Net::default(),
        };
        let seen = within(&rules, move || {
            let mut pair = UnixStream::pair().unwrap();
            pair.0.write_all(b"x").unwrap();
            let mut heard = [0u8; 1];
            pair.1.read_exact(&mut heard).unwrap();
            let mut params = [0u64; 15];
            // SAFETY: params is 120 zeroed bytes, the size of io_uring_params.
            let ring =
                unsafe { libc::syscall(libc::SYS_io_uring_setup, 1u32, params.as_mut_ptr()) };
            let ring = (ring < 0).then(|| std::io::Error::last_os_error().raw_os_error());
            // SAFETY: a stream TCP socket the filter allows, closed below.
            let tcp = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
            assert!(tcp >= 0, "{}", std::io::Error::last_os_error());
            // SAFETY: tcp is an open socket of this thread.
            let listening = unsafe { libc::listen(tcp, 1) };
            let listen = (listening < 0).then(|| std::io::Error::last_os_error().raw_os_error());
            // SAFETY: tcp is open and closed once.
            unsafe { libc::close(tcp) };
            (
                refusal(UnixStream::connect(&named)),
                refusal(UnixStream::connect_addr(&address)),
                own_datagram(&own.join("d.sock")),
                ring.flatten(),
                listen.flatten(),
                heard,
            )
        });
        let Some(seen) = seen else {
            return;
        };
        let refused = Some(libc::EPERM);
        let expected = if super::abi().unwrap() < crate::UNIX_FROM {
            (refused, refused, Err(refused), refused, refused, *b"x")
        } else {
            (
                Some(libc::EACCES),
                refused,
                Ok(*b"own"),
                refused,
                refused,
                *b"x",
            )
        };
        assert_eq!(seen, expected);
    }

    fn own_datagram(at: &std::path::Path) -> Result<[u8; 3], Option<i32>> {
        let bound = UnixDatagram::bind(at).map_err(|error| error.raw_os_error())?;
        let sender = UnixDatagram::unbound().map_err(|error| error.raw_os_error())?;
        let sent = sender.send_to(b"own", at);
        sent.map_err(|error| error.raw_os_error())?;
        let mut heard = [0u8; 3];
        bound
            .recv(&mut heard)
            .map_err(|error| error.raw_os_error())?;
        Ok(heard)
    }

    #[test]
    fn a_confined_thread_makes_udp_sockets_only_from_abi_10_and_they_bind_connect_and_send_nowhere()
    {
        let seen = within(&Rules::default(), || {
            // SAFETY: an inet datagram socket, owned below.
            let made = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
            if made < 0 {
                return Err(std::io::Error::last_os_error().raw_os_error());
            }
            // SAFETY: made is an open socket that nothing else owns.
            let socket = unsafe { UdpSocket::from_raw_fd(made) };
            // SAFETY: an ifreq is plain bytes, and all zero is a valid one.
            let mut asked: libc::ifreq = unsafe { std::mem::zeroed() };
            asked.ifr_name[0] = b'l' as libc::c_char;
            asked.ifr_name[1] = b'o' as libc::c_char;
            // SAFETY: asked is a live ifreq naming lo, and made is open.
            let flags = unsafe { libc::ioctl(made, libc::SIOCGIFFLAGS, &raw mut asked) };
            // SAFETY: a ping socket, closed below if it is made.
            let ping = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP) };
            let pinged = (ping < 0).then(|| std::io::Error::last_os_error().raw_os_error());
            if ping >= 0 {
                // SAFETY: ping is open and closed once.
                unsafe { libc::close(ping) };
            }
            Ok((
                flags,
                refusal(socket.connect("127.0.0.1:9")),
                refusal(socket.send_to(b"x", "127.0.0.1:9")),
                refusal(UdpSocket::bind("127.0.0.1:0")),
                pinged.flatten(),
            ))
        });
        let Some(seen) = seen else {
            return;
        };
        let refused = Some(libc::EACCES);
        let expected = if super::abi().unwrap() < crate::UDP_FROM {
            Err(Some(libc::EPERM))
        } else {
            Ok((0, refused, refused, refused, Some(libc::EPERM)))
        };
        assert_eq!(seen, expected);
    }

    #[test]
    fn rules_hold_the_folders_they_named_when_made_whatever_a_path_names_later() {
        let root = tempfile::tempdir().unwrap();
        let readable = root.path().join("readable");
        let hidden = root.path().join("hidden");
        for folder in [&readable, &hidden] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("file"), "words").unwrap();
        }
        let rules = Rules {
            read: vec![readable.clone()],
            write: Vec::new(),
            net: Net::default(),
        };
        let made = match (rules.confined(), super::abi()) {
            (Ok(confined), Ok(_)) => confined,
            (Err(refused), Err(below)) => {
                assert_eq!(refused.to_string(), below.to_string());
                return;
            }
            (confined, abi) => panic!("{:?} at {abi:?}", confined.err()),
        };
        let moved = root.path().join("moved");
        std::fs::rename(&readable, &moved).unwrap();
        std::os::unix::fs::symlink(&hidden, &readable).unwrap();
        let seen: Vec<_> = (0..2)
            .map(|_| {
                let confined = made.clone();
                let (moved, aliased) = (moved.join("file"), readable.join("file"));
                std::thread::spawn(move || {
                    confined.restrict_self().unwrap();
                    (
                        std::fs::read_to_string(moved).map_err(|error| error.kind()),
                        std::fs::read_to_string(aliased).map_err(|error| error.kind()),
                    )
                })
                .join()
                .unwrap()
            })
            .collect();
        let each = (Ok("words".to_owned()), Err(PermissionDenied));
        assert_eq!(seen, [each.clone(), each]);
    }

    fn decided(filter: &[libc::sock_filter], arch: u32, number: u32, args: [u32; 3]) -> u32 {
        let word = |at| match at {
            super::SYSCALL_NUMBER_AT => number,
            super::ARCH_AT => arch,
            super::FAMILY_AT => args[0],
            super::TYPE_AT => args[1],
            super::PROTOCOL_AT => args[2],
            other => panic!("a load at {other}"),
        };
        let (mut at, mut held) = (0, 0);
        loop {
            let step = filter[at];
            let taken = match step.code {
                super::LOAD_WORD => {
                    held = word(step.k);
                    0
                }
                super::AND_CONSTANT => {
                    held &= step.k;
                    0
                }
                super::JUMP_IF_EQUAL if held == step.k => step.jt,
                super::JUMP_IF_EQUAL => step.jf,
                super::JUMP_IF_AT_LEAST if held >= step.k => step.jt,
                super::JUMP_IF_AT_LEAST => step.jf,
                super::RETURN => return step.k,
                other => panic!("a step coded {other}"),
            };
            at += 1 + usize::from(taken);
        }
    }

    #[test]
    fn each_filter_admits_its_sockets_and_listen_and_refuses_the_rest_on_eperm() {
        let native = super::NATIVE_ARCH;
        let (socket, listen_call) = (libc::SYS_socket as u32, libc::SYS_listen as u32);
        let (ring, read) = (libc::SYS_io_uring_setup as u32, libc::SYS_read as u32);
        let (inet, inet6, unix) = (
            libc::AF_INET as u32,
            libc::AF_INET6 as u32,
            libc::AF_UNIX as u32,
        );
        let (stream, datagram, raw) = (
            libc::SOCK_STREAM as u32,
            libc::SOCK_DGRAM as u32,
            libc::SOCK_RAW as u32,
        );
        let cloexec = libc::SOCK_CLOEXEC as u32;
        let (tcp, udp_protocol, icmp, udplite) = (
            libc::IPPROTO_TCP as u32,
            libc::IPPROTO_UDP as u32,
            libc::IPPROTO_ICMP as u32,
            libc::IPPROTO_UDPLITE as u32,
        );
        let (allow, refuse) = (super::ALLOW, super::REFUSE_WITH_EPERM);
        let admits = |yes: bool| if yes { allow } else { refuse };
        let shapes = [
            super::Inet::Any,
            super::Inet::Stream,
            super::Inet::StreamAndDatagram,
        ];
        for inet_sockets in shapes {
            for listen in [false, true] {
                for own_unix in [false, true] {
                    let sockets = super::Sockets {
                        inet: inet_sockets,
                        listen,
                        unix: own_unix,
                    };
                    let filter = super::filtered(sockets);
                    let on = |arch, number, args| decided(&filter, arch, number, args);
                    let any_inet = matches!(inet_sockets, super::Inet::Any);
                    let udp = !matches!(inet_sockets, super::Inet::Stream);
                    let seen = [
                        on(native, socket, [inet, stream | cloexec, 0]),
                        on(native, socket, [inet6, stream, tcp]),
                        on(native, socket, [inet, datagram | cloexec, 0]),
                        on(native, socket, [inet6, datagram, udp_protocol]),
                        on(native, socket, [inet, datagram, icmp]),
                        on(native, socket, [inet, datagram, udplite]),
                        on(native, socket, [inet, raw, 0]),
                        on(native, socket, [unix, stream, 0]),
                        on(native, socket, [unix, datagram | cloexec, 0]),
                        on(native, listen_call, [0; 3]),
                        on(native, ring, [0; 3]),
                        on(native, super::X32_SYSCALL_BIT | socket, [inet, stream, 0]),
                        on(0, socket, [inet, stream, 0]),
                        on(native, read, [0; 3]),
                    ];
                    let expected = [
                        allow,
                        allow,
                        admits(udp),
                        admits(udp),
                        admits(any_inet),
                        admits(any_inet),
                        admits(any_inet),
                        admits(own_unix),
                        admits(own_unix),
                        admits(listen),
                        refuse,
                        refuse,
                        refuse,
                        allow,
                    ];
                    assert_eq!(seen, expected, "{sockets:?}");
                }
            }
        }
    }

    #[test]
    fn a_network_of_its_own_leaves_udp_to_its_namespace_and_the_hosts_holds_it_by_port() {
        let (tcp, sends) = (super::CONNECT_TCP, super::CONNECT_SEND_UDP);
        let udp_rights = super::BIND_UDP | sends;
        let socket = libc::SYS_socket as u32;
        let datagram = [
            libc::AF_INET as u32,
            libc::SOCK_DGRAM as u32,
            libc::IPPROTO_UDP as u32,
        ];
        for holds_udp in [false, true] {
            let kernel = super::Kernel {
                holds_udp,
                holds_unix: false,
            };
            let own = Net::Ports {
                connect: vec![443],
                peers: vec![40000],
                listen: true,
            };
            let (handled, filter) = super::network(&own, kernel);
            assert_eq!(handled, tcp);
            assert_eq!(super::reached(&own, handled), [(443, tcp), (40000, tcp)]);
            let admitted = decided(&filter, super::NATIVE_ARCH, socket, datagram);
            assert_eq!(admitted, super::ALLOW, "holds udp {holds_udp}");
            let hosts = Net::Ports {
                connect: vec![443],
                peers: Vec::new(),
                listen: false,
            };
            let (handled, filter) = super::network(&hosts, kernel);
            let expected = if holds_udp {
                udp_rights
            } else {
                super::NO_NET_RIGHT
            };
            assert_eq!(handled & udp_rights, expected);
            assert_eq!(handled & super::BIND_TCP, super::BIND_TCP);
            assert_eq!(super::reached(&hosts, handled), [(443, tcp)]);
            let admitted = decided(&filter, super::NATIVE_ARCH, socket, datagram);
            let expected = if holds_udp {
                super::ALLOW
            } else {
                super::REFUSE_WITH_EPERM
            };
            assert_eq!(admitted, expected, "holds udp {holds_udp}");
        }
    }

    #[test]
    fn a_kernel_that_holds_unix_sockets_handles_their_lookup_and_admits_them_and_one_below_refuses()
    {
        let socket = libc::SYS_socket as u32;
        let stream = [libc::AF_UNIX as u32, libc::SOCK_STREAM as u32, 0];
        for holds_unix in [false, true] {
            let kernel = super::Kernel {
                holds_udp: true,
                holds_unix,
            };
            let handled = super::handled_fs(kernel) & super::RESOLVE_UNIX;
            let expected = if holds_unix { super::RESOLVE_UNIX } else { 0 };
            assert_eq!(handled, expected);
            for net in [Net::default(), Net::Own] {
                let (_, filter) = super::network(&net, kernel);
                let admitted = decided(&filter, super::NATIVE_ARCH, socket, stream);
                let expected = if holds_unix {
                    super::ALLOW
                } else {
                    super::REFUSE_WITH_EPERM
                };
                assert_eq!(admitted, expected, "{net:?}, holds unix {holds_unix}");
            }
        }
    }

    #[test]
    fn a_confined_thread_with_its_own_network_binds_udp_and_sends_it_to_a_port_no_rule_names() {
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = peer.local_addr().unwrap();
        let rules = Rules {
            read: Vec::new(),
            write: Vec::new(),
            net: Net::Ports {
                connect: Vec::new(),
                peers: Vec::new(),
                listen: true,
            },
        };
        let seen = within(&rules, move || {
            let socket = UdpSocket::bind("127.0.0.1:0").map_err(|error| error.raw_os_error())?;
            let sent = socket.send_to(b"carried", to);
            sent.map_err(|error| error.raw_os_error())
        });
        let Some(seen) = seen else {
            return;
        };
        assert_eq!(seen, Ok(7));
        let mut carried = [0u8; 16];
        let (read, _) = peer.recv_from(&mut carried).unwrap();
        assert_eq!(&carried[..read], b"carried");
    }

    #[test]
    fn a_confined_thread_signals_no_process_outside_it() {
        let mut outside = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = outside.id() as libc::pid_t;
        let seen = within(&Rules::default(), move || {
            // SAFETY: signal 0 only asks whether the process may be signalled.
            let answered = unsafe { libc::kill(pid, 0) };
            (answered, std::io::Error::last_os_error().raw_os_error())
        });
        outside.kill().unwrap();
        outside.wait().unwrap();
        let Some(seen) = seen else {
            return;
        };
        assert_eq!(seen, (-1, Some(libc::EPERM)));
    }
}
