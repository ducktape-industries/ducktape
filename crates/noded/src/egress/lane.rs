//! The `ducktape/egress` lane's member end: it takes the read hops halo nodes hand it, each answered
//! by `read::hopped`. A halo node reads its own egress over `ducktape/halo` (halo-node lane/own.rs).
use std::num::NonZeroUsize;
use std::sync::Arc;

use egress_lane::LANE;
use halo::Halo;

use crate::{Context, Daemon, Result};

pub(crate) fn bind(
    halo: &Halo,
    backlog: NonZeroUsize,
) -> Result<Arc<halo::Streams<Arc<halo::Links>>>> {
    Ok(Arc::new(halo.plane().streams(LANE, backlog.get())?))
}

pub(crate) fn spawn<E: Context>(daemon: Arc<Daemon<E>>, rpc: tokio::runtime::Handle) {
    let streams = daemon.egress_lane.clone();
    let hops = rpc.clone();
    rpc.spawn(async move {
        while let Some(inbound) = streams.accept().await {
            hops.spawn(crate::egress::read::hopped(daemon.clone(), inbound));
        }
    });
}
