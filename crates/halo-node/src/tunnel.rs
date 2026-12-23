//! A Unix socket in a workspace whose every connection goes over halo to a member on the
//! `ducktape/halo` lane: a halo's way to its network waits until a member it dials holds a link, and
//! one to a single member closes at once while halo holds no link to it.
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Halo, Linked, Links, Plane};
use halo_lane::LANE as HALO_LANE;
use node_client::Client;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::mesh::TARGET;

pub const MEMBER: &str = "halo-member.sock";
pub const ATTACHED: &str = "halo-attached.sock";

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
        let listener = std::os::unix::net::UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Tunnel {
            listener,
            path: path.to_owned(),
            class,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub fn client(&self) -> node_client::Result<Client> {
        Client::over_unix(self.path.clone())
    }

    pub(crate) fn serve(
        self,
        plane: Plane<Arc<Links>>,
        linked: watch::Receiver<Vec<Way>>,
    ) -> std::io::Result<(watch::Receiver<Option<PublicKey>>, AbortHandle)> {
        let listener = UnixListener::from_std(self.listener)?;
        let (passing, through) = watch::channel(None);
        let class = self.class;
        let ways = Ways {
            linked,
            passing: Arc::new(passing),
        };
        let accepting = tokio::spawn(accepting(listener, move |local| {
            let plane = plane.clone();
            let open = move |member: PublicKey| {
                let plane = plane.clone();
                async move { plane.open(HALO_LANE, &member, class, &[]).await }
            };
            tokio::spawn(piped(local, open, ways.clone()));
        }));
        Ok((through, accepting.abort_handle()))
    }

    /// Carries each connection to `member` alone and closes one it cannot carry, so its client fails
    /// as it would at an address nobody answers.
    pub(crate) fn serve_member(
        self,
        halo: Arc<Halo>,
        member: PublicKey,
    ) -> std::io::Result<AbortHandle> {
        let listener = UnixListener::from_std(self.listener)?;
        let class = self.class;
        let accepting = tokio::spawn(accepting(listener, move |local| {
            tokio::spawn(carried(local, halo.clone(), member.clone(), class));
        }));
        Ok(accepting.abort_handle())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Way {
    pub(crate) member: PublicKey,
    pub(crate) since_ms: u64,
}

pub(crate) fn ways(dialing: &[PublicKey], connected: &[Linked]) -> Vec<Way> {
    dialing
        .iter()
        .filter_map(|member| {
            let link = connected.iter().find(|link| link.key == *member)?;
            Some(Way {
                member: member.clone(),
                since_ms: link.since_ms,
            })
        })
        .collect()
}

#[derive(Clone)]
struct Ways {
    linked: watch::Receiver<Vec<Way>>,
    passing: Arc<watch::Sender<Option<PublicKey>>>,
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

fn unlinked(error: &halo::transport::Error) -> bool {
    matches!(error, halo::transport::Error::Unreachable(_))
}

enum Passed {
    Through,
    Answered,
    Unlinked,
}

fn passes_through(passing: &mut Option<PublicKey>, member: &PublicKey) -> bool {
    let another_member = passing.as_ref() != Some(member);
    if another_member {
        *passing = Some(member.clone());
    }
    another_member
}

async fn piped<O, F, S>(mut local: UnixStream, open: O, mut ways: Ways)
where
    O: Fn(PublicKey) -> F,
    F: std::future::Future<Output = Result<S, halo::transport::Error>>,
    S: AsyncRead + AsyncWrite,
{
    loop {
        let linked = match ways.linked.wait_for(|linked| !linked.is_empty()).await {
            Ok(linked) => linked.clone(),
            Err(_) => return,
        };
        match passed(&mut local, &open, &ways.passing, linked).await {
            Passed::Through | Passed::Answered => return,
            Passed::Unlinked => {}
        }
        if ways.linked.changed().await.is_err() {
            return;
        }
    }
}

async fn passed<O, F, S>(
    local: &mut UnixStream,
    open: &O,
    passing: &watch::Sender<Option<PublicKey>>,
    linked: Vec<Way>,
) -> Passed
where
    O: Fn(PublicKey) -> F,
    F: std::future::Future<Output = Result<S, halo::transport::Error>>,
    S: AsyncRead + AsyncWrite,
{
    let mut failures = Vec::new();
    for Way { member, .. } in linked {
        let stream = match open(member.clone()).await {
            Ok(stream) => stream,
            Err(error) => {
                unopened(&member, &error);
                failures.push(error);
                continue;
            }
        };
        passing.send_if_modified(|passing| passes_through(passing, &member));
        copied(local, stream, &member).await;
        return Passed::Through;
    }
    let a_member_answered = failures.iter().any(|error| !unlinked(error));
    if a_member_answered {
        return Passed::Answered;
    }
    Passed::Unlinked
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
