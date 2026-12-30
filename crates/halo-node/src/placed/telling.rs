//! When a halo tells its network a fact of its computer (what it runs, the grants it accepts): once it is
//! listed, and where the network did not take all of it, again only once something moved that could change
//! that answer. Each answer is said once.
use abi::{Refusal, reason};

use super::TARGET;
use super::state::{self, Moved};

#[cfg(test)]
mod tests;

pub(super) struct Telling {
    due_from: Option<u64>,
    voted_version_begins: u64,
    answered_at: u64,
    untaken: Option<Untaken>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Untaken {
    NodeAway,
    QuestionUnknown,
    VersionBelow(String),
    Refused(String),
}

impl From<node_client::Error> for Untaken {
    fn from(error: node_client::Error) -> Untaken {
        if state::away(&error) {
            return Untaken::NodeAway;
        }
        match error {
            node_client::Error::Refused(refusal) => refusal.into(),
            unread => Untaken::Refused(unread.to_string()),
        }
    }
}

impl From<Refusal> for Untaken {
    fn from(refusal: Refusal) -> Untaken {
        match refusal.reason.as_str() {
            reason::PROTOCOL => Untaken::QuestionUnknown,
            reason::UNSUPPORTED => Untaken::VersionBelow(refusal.sentence),
            _ => Untaken::Refused(refusal.sentence),
        }
    }
}

pub(super) fn is_heard(answer: &Result<(), Untaken>) -> bool {
    matches!(
        answer,
        Ok(()) | Err(Untaken::QuestionUnknown | Untaken::VersionBelow(_))
    )
}

impl Telling {
    pub(super) fn new() -> Telling {
        Telling {
            due_from: Some(0),
            voted_version_begins: 0,
            answered_at: 0,
            untaken: None,
        }
    }

    pub(super) fn due(&self, height: u64) -> bool {
        self.due_from.is_some_and(|from| height >= from)
    }

    /// The network keeps nothing of what it was told.
    pub(super) fn forgotten(&mut self) {
        self.due_from = Some(0);
        self.untaken = None;
    }

    pub(super) fn answered(
        &mut self,
        height: u64,
        answer: Result<(), Untaken>,
    ) -> Option<&Untaken> {
        let untaken = match answer {
            Ok(()) => {
                self.due_from = None;
                self.untaken = None;
                return None;
            }
            Err(Untaken::NodeAway) => return None,
            Err(untaken) => untaken,
        };
        self.answered_at = height;
        self.due_from = Some(self.voted_version_begins).filter(|begins| *begins > height);
        let said_before = self.untaken.as_ref() == Some(&untaken);
        let untaken: &Untaken = self.untaken.insert(untaken);
        (!said_before).then_some(untaken)
    }

    pub(super) fn moved(&mut self, moved: &Moved, halo: Option<&str>) {
        if let Moved::Version { begins } = moved {
            self.voted_version_begins = *begins;
        }
        let Some(untaken) = &self.untaken else {
            return;
        };
        let due_from = match moved {
            Moved::EveryCode => Some(0),
            Moved::Codes(programs) => {
                let of_halo = programs
                    .iter()
                    .any(|program| Some(program.as_str()) == halo);
                of_halo.then_some(0)
            }
            Moved::Placements(_) => matches!(untaken, Untaken::Refused(_)).then_some(0),
            Moved::Version { begins } => Some(*begins).filter(|begins| *begins > self.answered_at),
            Moved::Untold => None,
        };
        self.due_from = due_from.or(self.due_from);
    }
}

impl Untaken {
    pub(super) fn say(&self, network: &str) {
        let version = node_home::build_version();
        match self {
            Untaken::NodeAway => {}
            Untaken::QuestionUnknown => tracing::info!(
                target: TARGET,
                event = "halo_version_untold",
                network,
                version,
                "{network} does not record yet which version each computer runs; this halo works as before and is recorded once {network} is updated"
            ),
            Untaken::VersionBelow(why) => tracing::info!(
                target: TARGET,
                event = "halo_version_untold",
                network,
                version,
                %why,
                "{network} does not record yet which version each computer runs; this halo works as before and is recorded once {network} begins the version that does"
            ),
            Untaken::Refused(why) => tracing::warn!(
                target: TARGET,
                event = "halo_version_refused",
                network,
                version,
                %why,
                "{network} refused to record which version this halo runs; the halo tells it again once its row, a placement or the halo program's code moves"
            ),
        }
    }
}
