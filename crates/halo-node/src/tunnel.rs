//! A Unix socket in a workspace whose every connection goes over halo to a member on the
//! `ducktape/halo` lane: who dials the members guides each connection to the one it opens to next, and
//! one to a single member closes at once while halo holds no link to it.
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Halo, Linked, Links, Plane, Refusal};
use halo_lane::LANE as HALO_LANE;
use node_client::Client;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::mesh::TARGET;

pub const MEMBER: &str = node_home::names::HALO_MEMBER;
pub const ATTACHED: &str = node_home::names::HALO_ATTACHED;
pub(crate) const CARRYING: &str = node_home::names::HALO_CARRYING;

pub struct Tunnel {
    listener: std::os::unix::net::UnixListener,
    path: PathBuf,
    class: Class,
}

impl Tunnel {
    pub fn bind(path: &Path, class: Class) -> std::io::Result<Tunnel> {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let at = address_of(path)?;
        let listener = std::os::unix::net::UnixListener::bind(&at)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Tunnel {
            listener,
            path: at,
            class,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Its client while it goes to one member alone.
    pub fn client(&self) -> node_client::Result<Client> {
        Client::over_unix(self.path.clone())
    }

    /// Its client while a guide has it go to one member after another, `moves` telling of each time
    /// the one it goes to changes.
    pub(crate) fn client_of_ways(
        &self,
        moves: watch::Receiver<u64>,
    ) -> node_client::Result<Client> {
        Client::over_ways(self.path.clone(), moves)
    }

    pub(crate) fn serve(
        self,
        plane: Plane<Arc<Links>>,
        guide: impl Guide,
    ) -> std::io::Result<AbortHandle> {
        let listener = UnixListener::from_std(self.listener)?;
        let class = self.class;
        let accepting = tokio::spawn(accepting(listener, move |local| {
            let plane = plane.clone();
            let open = move |member: PublicKey| {
                let plane = plane.clone();
                async move { plane.open(HALO_LANE, &member, class, &[]).await }
            };
            tokio::spawn(piped(local, open, guide.clone()));
        }));
        Ok(accepting.abort_handle())
    }

    /// Carries each connection to `member` alone and closes one it cannot carry, so its client fails
    /// as it would at an address nobody answers.
    pub(crate) fn serve_member(
        self,
        halo: Arc<Halo>,
        member: PublicKey,
    ) -> std::io::Result<Accepting> {
        let listener = UnixListener::from_std(self.listener)?;
        let class = self.class;
        let accepting = tokio::spawn(accepting(listener, move |local| {
            tokio::spawn(carried(local, halo.clone(), member.clone(), class));
        }));
        Ok(Accepting(accepting.abort_handle()))
    }
}

fn address_of(path: &Path) -> std::io::Result<PathBuf> {
    let Err(too_long) = std::os::unix::net::SocketAddr::from_pathname(path) else {
        return Ok(path.to_owned());
    };
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(too_long);
    };
    by_its_number(folder).map(|folder| folder.join(name))
}

#[cfg(target_os = "linux")]
fn by_its_number(folder: &Path) -> std::io::Result<PathBuf> {
    use std::collections::BTreeMap;
    use std::fs::File;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::MetadataExt as _;
    use std::sync::Mutex;
    static KEPT_OPEN: Mutex<BTreeMap<(u64, u64), File>> = Mutex::new(BTreeMap::new());
    let opening = File::open(folder)?;
    let meta = opening.metadata()?;
    let mut opened = KEPT_OPEN
        .lock()
        .expect("the folders lock is never poisoned");
    let held = opened.entry((meta.dev(), meta.ino())).or_insert(opening);
    Ok(PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd())))
}

#[cfg(not(target_os = "linux"))]
fn by_its_number(folder: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(folder)?;
    Ok(PathBuf::from(format!(
        "/.vol/{}/{}",
        meta.dev(),
        meta.ino()
    )))
}

/// A client whose every request goes over halo to one member or fails, for as long as this is held.
pub(crate) struct ToMember {
    pub(crate) client: Client,
    socket: PathBuf,
    no_node: Arc<AtomicBool>,
    _accepting: Accepting,
}

impl ToMember {
    pub(crate) fn over(
        plane: Plane<Arc<Links>>,
        member: PublicKey,
        socket: &Path,
    ) -> crate::Result<ToMember> {
        let tunnel = Tunnel::bind(socket, Class::Member)?;
        let client = tunnel.client()?;
        let no_node = Arc::new(AtomicBool::new(false));
        let guide = Once {
            member,
            no_node: no_node.clone(),
        };
        let accepting = tunnel.serve(plane, guide)?;
        Ok(ToMember {
            client,
            socket: socket.to_owned(),
            no_node,
            _accepting: Accepting(accepting),
        })
    }

    /// Whether the member's halo answered the last request with that no node is there to take it.
    pub(crate) fn keeps_no_node(&self) -> bool {
        self.no_node.load(Ordering::Relaxed)
    }
}

impl Drop for ToMember {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Tries each connection at one member, once.
#[derive(Clone)]
struct Once {
    member: PublicKey,
    no_node: Arc<AtomicBool>,
}

impl Guide for Once {
    async fn next(&mut self, before: Option<Unopened>) -> Option<PublicKey> {
        let no_node = before == Some(Unopened::NoNode);
        self.no_node.store(no_node, Ordering::Relaxed);
        before.is_none().then(|| self.member.clone())
    }
}

/// A tunnel to a single member, which takes connections for as long as this is held.
pub(crate) struct Accepting(AbortHandle);

impl Drop for Accepting {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The links a member is reached over: another way once one of them ended, which may have cut an ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Way {
    pub(crate) member: PublicKey,
    pub(crate) since_ms: u64,
    pub(crate) ended: u64,
}

impl Way {
    pub fn member(&self) -> &PublicKey {
        &self.member
    }
}

pub(crate) fn ways(dialing: &[PublicKey], connected: &[Linked]) -> Vec<Way> {
    dialing
        .iter()
        .filter_map(|member| {
            let link = connected.iter().find(|link| link.key == *member)?;
            Some(Way {
                member: member.clone(),
                since_ms: link.since_ms,
                ended: link.ended,
            })
        })
        .collect()
}

/// Names the members one connection is tried at, one after another; each connection has its own.
pub(crate) trait Guide: Clone + Send + 'static {
    /// The member to open it to now, once there is one, after what came of the last; `None` closes it.
    fn next(&mut self, before: Option<Unopened>) -> impl Future<Output = Option<PublicKey>> + Send;
}

/// Why a member took no connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unopened {
    /// No link carried the ask to it.
    Unlinked,
    /// Its halo answered that no node is there to take one.
    NoNode,
    /// It answered and did not take it.
    Refused,
}

impl Unopened {
    fn by(error: &halo::transport::Error) -> Unopened {
        match error {
            halo::transport::Error::Unreachable(_) => Unopened::Unlinked,
            halo::transport::Error::Refused {
                reason: Refusal::Unbound,
                ..
            } => Unopened::NoNode,
            _ => Unopened::Refused,
        }
    }
}

async fn accepting(listener: UnixListener, each: impl Fn(UnixStream) + Send) {
    let mut failed: u64 = 0;
    loop {
        let local = match listener.accept().await {
            Ok((local, _)) => local,
            Err(error) => {
                failed += 1;
                if failed.is_power_of_two() {
                    tracing::warn!(
                        target: TARGET,
                        event = "egress_tunnel_unaccepted",
                        %error,
                        attempts = failed,
                        "the halo node's tunnel could not take a connection; it takes the next"
                    );
                }
                continue;
            }
        };
        each(local);
    }
}

async fn carried(mut local: UnixStream, halo: Arc<Halo>, member: PublicKey, class: Class) {
    let opened = async {
        if halo.path(&member).is_none() {
            return Err(halo::transport::Error::Unreachable(member.clone()));
        }
        halo.plane().open(HALO_LANE, &member, class, &[]).await
    };
    match opened.await {
        Ok(stream) => copied(&mut local, stream, &member).await,
        Err(error) => unopened(&member, &error),
    }
}

async fn piped<O, F, S>(mut local: UnixStream, open: O, mut guide: impl Guide)
where
    O: Fn(PublicKey) -> F,
    F: Future<Output = Result<S, halo::transport::Error>>,
    S: AsyncRead + AsyncWrite,
{
    let mut before = None;
    while let Some(member) = guide.next(before).await {
        let error = match open(member.clone()).await {
            Ok(stream) => return copied(&mut local, stream, &member).await,
            Err(error) => error,
        };
        unopened(&member, &error);
        before = Some(Unopened::by(&error));
    }
}

fn unopened(member: &PublicKey, error: &halo::transport::Error) {
    tracing::debug!(
        target: TARGET,
        event = "egress_member_unreached",
        %member,
        %error,
        "the halo node could not open the halo lane to a member"
    );
}

async fn copied<S: AsyncRead + AsyncWrite>(local: &mut UnixStream, stream: S, member: &PublicKey) {
    tracing::debug!(
        target: TARGET,
        event = "egress_tunnel_opened",
        %member,
        "a connection through the halo node's tunnel went to a member"
    );
    let mut stream = Box::pin(stream);
    match tokio::io::copy_bidirectional(local, &mut stream).await {
        Ok((asked, answered)) => tracing::debug!(
            target: TARGET,
            event = "egress_tunnel_ended",
            %member,
            asked,
            answered,
            "a connection through the halo node's tunnel ended"
        ),
        Err(error) => tracing::debug!(
            target: TARGET,
            event = "egress_tunnel_cut",
            %error,
            "a connection through the halo node's tunnel ended with an error"
        ),
    }
}

#[cfg(test)]
mod tests;
