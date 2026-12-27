// The signals that stop this program: Ctrl-C, its terminal closed, and git ending it. Once one is listened for, it no
// longer ends the program by itself, so whoever made these answers to them until the program ends. git passes on what
// the terminal already sent here, so a second one is no second asking.

use tokio::signal::unix::{Signal, SignalKind, signal};

const STOPPED: i32 = 130;

pub(crate) struct Stops([Signal; 3]);

impl Stops {
    pub(crate) fn listened_for() -> Result<Stops, String> {
        let on = |kind| signal(kind).map_err(|error| format!("this program's signals: {error}"));
        Ok(Stops([
            on(SignalKind::interrupt())?,
            on(SignalKind::terminate())?,
            on(SignalKind::hangup())?,
        ]))
    }

    pub(crate) async fn heard(&mut self) {
        let [interrupt, terminate, hangup] = &mut self.0;
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            _ = hangup.recv() => {}
        }
    }

    pub(crate) fn end_the_program_from_here_on(mut self) {
        tokio::spawn(async move {
            self.heard().await;
            std::process::exit(STOPPED)
        });
    }
}
