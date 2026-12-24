//! The halo lane: a halo node, or an app that reached this node through a coordinator, speaks to it
//! only over halo, so this node serves its API (`server::api`) on the `ducktape/halo` lane, each halo
//! stream one HTTP connection, without what `server::router` adds at the node's own address. What it
//! holds is its link's.
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Arc;

use ::halo::{Halo, Transport};
use ::halo_lane::LANE;
use connections::http::{Caller, Door, Listening};

use crate::{Context, Daemon, Result};

const TARGET: &str = "ducktape::halo";

pub(crate) type Lane = Arc<::halo::Streams<Arc<::halo::Links>>>;

type Stream = Pin<Box<::halo::Paced<<Arc<::halo::Links> as Transport>::Stream>>>;

pub(crate) fn bind(halo: &Halo, backlog: NonZeroUsize) -> Result<Lane> {
    Ok(Arc::new(halo.plane().streams(LANE, backlog.get())?))
}

struct LaneDoor(Lane);

impl Door for LaneDoor {
    type Io = Stream;

    async fn accept(&mut self) -> (Stream, Caller) {
        let Some(inbound) = self.0.accept().await else {
            return std::future::pending().await;
        };
        let caller = Caller::of(inbound.stream.get_ref().held().clone(), None);
        (Box::pin(inbound.stream), caller)
    }
}

pub(crate) fn spawn<E: Context>(daemon: Arc<Daemon<E>>, rpc: tokio::runtime::Handle) {
    let lane = daemon.halo_lane.clone();
    let router = crate::server::halo_lane_router(daemon);
    rpc.spawn(served(lane, router));
}

pub(crate) async fn served(lane: Lane, router: axum::Router) {
    let router = router.into_make_service_with_connect_info::<Caller>();
    if let Err(error) = axum::serve(Listening(LaneDoor(lane)), router).await {
        tracing::error!(
            target: TARGET,
            event = "halo_lane_stopped",
            %error,
            "this node stopped serving its API on the halo lane"
        );
    }
}
