//! A halo's one way to its network: a Unix socket in its workspace whose every connection goes
//! over halo to a member on the `ducktape/halo` lane, trying the members in the order its round set;
//! while no member has a way to it (no link, a link that broke) it holds the connection until one comes back.
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Links, Plane};
use halo_lane::LANE as HALO_LANE;
use node_client::Client;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;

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

    pub fn client(&self) -> node_client::Result<Client> {
        Client::over_unix(self.path.clone())
    }

    pub(crate) fn serve(
        self,
        plane: Plane<Arc<Links>>,
        dialing: watch::Receiver<Vec<PublicKey>>,
        back: watch::Receiver<u64>,
    ) -> std::io::Result<watch::Receiver<Option<PublicKey>>> {
        let listener = UnixListener::from_std(self.listener)?;
        let (passing, through) = watch::channel(None);
        tokio::spawn(accepting(
            listener,
            plane,
            self.class,
            Ways {
                dialing,
                back,
                passing: Arc::new(passing),
            },
        ));
        Ok(through)
    }
}

#[derive(Clone)]
struct Ways {
    dialing: watch::Receiver<Vec<PublicKey>>,
    back: watch::Receiver<u64>,
    passing: Arc<watch::Sender<Option<PublicKey>>>,
}

async fn accepting(listener: UnixListener, plane: Plane<Arc<Links>>, class: Class, ways: Ways) {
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
        let plane = plane.clone();
        let open = move |member: PublicKey| {
            let plane = plane.clone();
            async move { plane.open(HALO_LANE, &member, class, &[]).await }
        };
        tokio::spawn(piped(local, open, ways.clone()));
    }
}

fn no_way(error: &halo::transport::Error) -> bool {
    use halo::transport::Error;
    matches!(error, Error::Unreachable(_) | Error::Io(_))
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
        let mark = *ways.back.borrow_and_update();
        let members = match ways.dialing.wait_for(|members| !members.is_empty()).await {
            Ok(members) => members.clone(),
            Err(_) => return,
        };
        let mut answered = false;
        for member in members {
            let stream = match open(member.clone()).await {
                Ok(stream) => stream,
                Err(error) => {
                    answered |= !no_way(&error);
                    tracing::debug!(
                        target: TARGET,
                        event = "egress_member_unreached",
                        %member,
                        %error,
                        "the halo node could not open the halo lane to a member"
                    );
                    continue;
                }
            };
            ways.passing
                .send_if_modified(|passing| passes_through(passing, &member));
            tracing::debug!(
                target: TARGET,
                event = "egress_tunnel_opened",
                %member,
                "a connection through the halo node's tunnel went to a member"
            );
            let mut stream = Box::pin(stream);
            match tokio::io::copy_bidirectional(&mut local, &mut stream).await {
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
            return;
        }
        if answered || ways.back.wait_for(|way| *way != mark).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests;
