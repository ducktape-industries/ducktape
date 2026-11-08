//! A halo node's one way to its network: a Unix socket in its workspace whose every connection goes
//! over halo to a member on the `ducktape/halo` lane, trying the members in the order its round set.
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Links, Streams};
use node_client::Client;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;

use crate::egress::TARGET;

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
        streams: Arc<Streams<Arc<Links>>>,
        dialing: watch::Receiver<Vec<PublicKey>>,
    ) -> std::io::Result<watch::Receiver<Option<PublicKey>>> {
        let listener = UnixListener::from_std(self.listener)?;
        let (passing, through) = watch::channel(None);
        tokio::spawn(accepting(
            listener,
            streams,
            self.class,
            dialing,
            Arc::new(passing),
        ));
        Ok(through)
    }
}

async fn accepting(
    listener: UnixListener,
    streams: Arc<Streams<Arc<Links>>>,
    class: Class,
    dialing: watch::Receiver<Vec<PublicKey>>,
    passing: Arc<watch::Sender<Option<PublicKey>>>,
) {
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
        let (streams, dialing, passing) = (streams.clone(), dialing.clone(), passing.clone());
        tokio::spawn(piped(local, streams, class, dialing, passing));
    }
}

async fn piped(
    mut local: UnixStream,
    streams: Arc<Streams<Arc<Links>>>,
    class: Class,
    mut dialing: watch::Receiver<Vec<PublicKey>>,
    passing: Arc<watch::Sender<Option<PublicKey>>>,
) {
    let members = match dialing.wait_for(|members| !members.is_empty()).await {
        Ok(members) => members.clone(),
        Err(_) => return,
    };
    for member in members {
        let stream = match streams.open(&member, class, &[]).await {
            Ok(stream) => stream,
            Err(error) => {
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
        passing.send_replace(Some(member.clone()));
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
}

#[cfg(test)]
mod tests;
