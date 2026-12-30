//! The halo lane: a halo node, or an app that reached this node through a coordinator, speaks to it
//! only over halo, so this node serves its API (`server::api`) on the `ducktape/halo` lane, each halo
//! stream one HTTP connection, without what `server::router` adds at the node's own address. What it
//! holds is its link's, and a link an introducer carried is told by its connection
//! (`Held::introduced`): `server` keeps from it what names this node, and `readers` judges the rest.
//! `browsers` serves the same API to a browser over its data channels.
use std::pin::Pin;
use std::sync::Arc;

use ::halo::{Ends as _, Plane, Transport};
use ::halo_lane::LANE;
use connections::http::{Caller, Door, Listening};

use crate::{Context, Daemon, Result};

const TARGET: &str = "ducktape::halo";

pub(crate) type Lane = Arc<::halo::Streams<Arc<::halo::Links>>>;

type Stream = Pin<Box<::halo::Paced<<Arc<::halo::Links> as Transport>::Stream>>>;

pub(crate) fn bind<T: Transport>(plane: &Plane<T>) -> Result<Arc<::halo::Streams<T>>> {
    Ok(Arc::new(plane.streams_taking_introduced(LANE)?))
}

struct LaneDoor(Lane);

impl Door for LaneDoor {
    type Io = Stream;

    async fn accept(&mut self) -> (Stream, Caller) {
        let Some(inbound) = self.0.accept().await else {
            return std::future::pending().await;
        };
        let caller = Caller::of(inbound.stream.held().clone(), None);
        (Box::pin(inbound.stream), caller)
    }
}

pub(crate) fn spawn<E: Context>(daemon: Arc<Daemon<E>>, rpc: tokio::runtime::Handle) {
    let lane = daemon.halo_lane.clone();
    let router = crate::server::halo_lane_router(daemon);
    rpc.spawn(served(lane, router));
}

pub(crate) async fn served(lane: Lane, router: axum::Router) {
    served_at(LaneDoor(lane), router).await;
}

pub(crate) async fn served_at<D: Door>(door: D, router: axum::Router) {
    let router = router.into_make_service_with_connect_info::<Caller>();
    if let Err(error) = axum::serve(Listening(door), router).await {
        tracing::error!(
            target: TARGET,
            event = "halo_lane_stopped",
            %error,
            "this node stopped serving its API over halo"
        );
    }
}
