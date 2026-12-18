//! The halo lane: a halo node, or an app that reached this node through a coordinator, speaks to it
//! only over halo, so this node serves its API on the `ducktape/halo` lane, each halo stream one
//! HTTP connection to the same route table its own door serves, less what needs a socket address.
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Arc;

use ::halo::{Halo, Transport};
use ::halo_lane::LANE;
use commonware_cryptography::ed25519::PublicKey;

use crate::{Context, Daemon, Result};

const TARGET: &str = "ducktape::halo";

pub(crate) type Lane = Arc<::halo::Streams<Arc<::halo::Links>>>;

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
    let lane = daemon.halo_lane.clone();
    let router = crate::server::halo_lane_router(daemon);
    rpc.spawn(served(lane, router));
}

pub(crate) async fn served(lane: Lane, router: axum::Router) {
    if let Err(error) = axum::serve(Connections(lane), router).await {
        tracing::error!(
            target: TARGET,
            event = "halo_lane_stopped",
            %error,
            "this node stopped serving its API on the halo lane"
        );
    }
}
