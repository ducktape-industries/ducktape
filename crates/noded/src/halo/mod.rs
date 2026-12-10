//! The halo lane: a halo node reaches the network only over halo, through a member, so this node
//! serves it frame submit, blob put, blob holds and verified reads on the `ducktape/halo` lane, each
//! halo stream one HTTP connection to the same handlers its own routes run.
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Arc;

use ::halo::{Halo, Transport};
use ::halo_lane::LANE;
use commonware_cryptography::ed25519::PublicKey;

use crate::{Context, Daemon, Result};

const TARGET: &str = "ducktape::halo";

type Lane = Arc<::halo::Streams<Arc<::halo::Links>>>;

type Connection = Pin<Box<::halo::Paced<<Arc<::halo::Links> as Transport>::Stream>>>;

pub(crate) fn bind(halo: &Halo, backlog: NonZeroUsize) -> Result<Lane> {
    Ok(Arc::new(halo.plane().streams(LANE, backlog.get())?))
}

struct Connections(Lane);

impl axum::serve::Listener for Connections {
    type Io = Connection;
    type Addr = PublicKey;

    async fn accept(&mut self) -> (Connection, PublicKey) {
        let Some(inbound) = self.0.accept().await else {
            return std::future::pending().await;
        };
        (Box::pin(inbound.stream), inbound.from)
    }

    fn local_addr(&self) -> std::io::Result<PublicKey> {
        Err(std::io::Error::other(
            "a halo lane has no address of its own",
        ))
    }
}

pub(crate) fn spawn<E: Context>(daemon: Arc<Daemon<E>>, rpc: tokio::runtime::Handle) {
    let connections = Connections(daemon.halo_lane.clone());
    let router = crate::server::halo_lane_router(daemon);
    rpc.spawn(async move {
        if let Err(error) = axum::serve(connections, router).await {
            tracing::error!(
                target: TARGET,
                event = "halo_lane_stopped",
                %error,
                "this node stopped serving its API to halo nodes"
            );
        }
    });
}
