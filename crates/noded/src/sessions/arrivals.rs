//! A player's arrival in a room whose leader has gone silent with nobody in it: a member that does
//! not lead the room hears it on the relay, as the room's program, and may lead it if no one does.
use abi::session::Session;
use live_wire::Control;
use tokio::sync::oneshot;

use super::chain::room_relay;
use super::leader::input_account;
use super::{Heard, News, TARGET};
use crate::live::{Inbound, Out};
use crate::{Context, Daemon, Result};

pub(super) async fn hear<E: Context>(
    daemon: std::sync::Arc<Daemon<E>>,
    session: Session,
    mut unneeded: oneshot::Receiver<()>,
) {
    let arrived = tokio::select! {
        _ = &mut unneeded => return,
        arrived = arrival(&daemon, &session) => arrived,
    };
    match arrived {
        Ok(true) => {
            let _ = daemon.sessions.send(Heard::of(session, News::Called));
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(target: TARGET, event = "session_unheard", program = %session.program, room = %session.room, %error, "this node cannot hear a silent room's players");
            let _ = unneeded.await;
        }
    }
}

async fn arrival<E: Context>(daemon: &Daemon<E>, session: &Session) -> Result<bool> {
    let (mut local, namespace) = room_relay(daemon, session).await?;
    let watch = Inbound::Control(Control::Watch {
        request: 1,
        namespace,
    });
    if local.inbound.send(watch).await.is_err() {
        return Ok(false);
    }
    while let Some(outs) = local.next().await {
        let arrived = outs.iter().any(|out| match out {
            Out::Control(Control::Announce {
                track,
                by,
                up: true,
                ..
            }) => input_account(&track.name) == Some(*by),
            _ => false,
        });
        if arrived {
            return Ok(true);
        }
    }
    Ok(false)
}
