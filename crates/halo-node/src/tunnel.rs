//! A halo node's one way to its network: a loopback HTTP address whose every connection goes over
//! halo to a member on the `ducktape/halo` lane, trying the members in the order its round set.
use std::sync::Arc;

use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Links, Streams};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::egress::TARGET;

pub struct Tunnel {
    listener: std::net::TcpListener,
    base: String,
    class: Class,
}

impl Tunnel {
    pub fn bind(class: Class) -> std::io::Result<Tunnel> {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let base = format!("http://{}", listener.local_addr()?);
        Ok(Tunnel {
            listener,
            base,
            class,
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub(crate) fn serve(
        self,
        streams: Arc<Streams<Arc<Links>>>,
        dialing: watch::Receiver<Vec<PublicKey>>,
    ) -> std::io::Result<watch::Receiver<Option<PublicKey>>> {
        let listener = TcpListener::from_std(self.listener)?;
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
    listener: TcpListener,
    streams: Arc<Streams<Arc<Links>>>,
    class: Class,
    dialing: watch::Receiver<Vec<PublicKey>>,
    passing: Arc<watch::Sender<Option<PublicKey>>>,
) {
    let mut failed: u64 = 0;
    loop {
        let tcp = match listener.accept().await {
            Ok((tcp, _)) => tcp,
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
        tokio::spawn(piped(tcp, streams, class, dialing, passing));
    }
}

async fn piped(
    mut tcp: TcpStream,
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
        passing.send_replace(Some(member));
        let mut stream = Box::pin(stream);
        if let Err(error) = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await {
            tracing::debug!(
                target: TARGET,
                event = "egress_tunnel_cut",
                %error,
                "a connection through the halo node's tunnel ended with an error"
            );
        }
        return;
    }
}
