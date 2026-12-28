//! The word that a node and the halo in its process are one computer, which whoever takes out of the network takes out
//! whole. Here alone both keys are at hand, so here each says it of the other: once the network lists the halo, and again
//! only once something its answer rests on moved, since another halo program may take what this one did not.
use commonware_cryptography::ed25519::PrivateKey;
use halo_node::Registration;
use node_client::Client;
use node_client::Error::Refused;
use program_client::Error;
use program_client::computer::Speaker;
use tokio::sync::watch;

use super::TARGET;
use crate::{Context, Daemon};

const SPEAKER: &str = concat!("ducktape-node/", env!("CARGO_PKG_VERSION"));

/// What the network's answer rests on: how the halo stands with it, and the code of the halo program that answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Asked {
    registration: Registration,
    program: Option<abi::BlobId>,
}

#[derive(Default)]
struct Word {
    answered: Option<Asked>,
    unsaid: Option<String>,
}

impl Word {
    fn is_due(&self, asked: &Asked) -> bool {
        let is_listed = matches!(asked.registration, Registration::Asked | Registration::Held);
        is_listed && asked.program.is_some() && self.answered.as_ref() != Some(asked)
    }

    /// Why the word stays unsaid, where that was not told before. A node that did not carry it gave no answer, so it
    /// stays due.
    fn answered(&mut self, asked: Asked, said: Result<bool, Error>) -> Option<&str> {
        let (is_answer, why) = match said {
            Ok(_) => (true, None),
            Err(why @ (Error::Client(Refused(_)) | Error::Said(_))) => (true, Some(why)),
            Err(why) => (false, Some(why)),
        };
        if is_answer {
            self.answered = Some(asked);
        }
        let why = why.map(|why| why.to_string());
        let is_told = why == self.unsaid;
        self.unsaid = why;
        self.unsaid.as_deref().filter(|_| !is_told)
    }
}

pub(super) async fn paired<E: Context>(
    daemon: &Daemon<E>,
    node: String,
    halo: &PrivateKey,
    mut registration: watch::Receiver<Registration>,
) {
    let client = Client::new(node).asking_as(daemon.key.clone());
    let speaker = Speaker {
        dir: &daemon.dir,
        client: &client,
        name: SPEAKER,
    };
    let mut tips = daemon.tips.subscribe();
    let mut word = Word::default();
    loop {
        tips.borrow_and_update();
        let asked = Asked {
            registration: *registration.borrow_and_update(),
            program: halo_program(daemon),
        };
        if word.is_due(&asked) {
            let said = speaker.pairs(&daemon.key, halo).await;
            if let Some(why) = word.answered(asked, said) {
                tracing::warn!(
                    target: TARGET,
                    event = "one_computer_unsaid",
                    why,
                    "the network does not hold this node and its halo as one computer yet"
                );
            }
        }
        let ended = tokio::select! {
            moved = registration.changed() => moved.is_err(),
            moved = tips.changed() => moved.is_err(),
        };
        if ended {
            return;
        }
    }
}

fn halo_program<E: Context>(daemon: &Daemon<E>) -> Option<abi::BlobId> {
    let view = daemon.view().ok()?;
    let source = view.source();
    source.code(source.role(abi::role::HALO).ok()?)
}

#[cfg(test)]
mod tests {
    use abi::{BlobId, Refusal, reason};

    use super::*;

    fn asked(registration: Registration, code: u8) -> Asked {
        Asked {
            registration,
            program: Some(BlobId::Sha256([code; 32])),
        }
    }

    fn refused() -> Result<bool, Error> {
        let refusal = Refusal::new(reason::UNAUTHORIZED, "neither listed nor a member");
        Err(Error::Client(Refused(refusal)))
    }

    #[test]
    fn a_word_the_network_answered_is_said_again_only_once_what_it_rests_on_moved() {
        let now = asked(Registration::Held, 1);
        for said in [Ok(true), Ok(false), refused()] {
            let mut word = Word::default();
            assert!(word.is_due(&now));
            word.answered(now, said);
            assert!(!word.is_due(&now));
            assert!(word.is_due(&asked(Registration::Held, 2)));
        }
    }

    #[test]
    fn a_halo_says_it_once_it_is_listed_whether_or_not_its_owner_claimed_it() {
        let word = Word::default();
        assert!(word.is_due(&asked(Registration::Asked, 1)));
        assert!(word.is_due(&asked(Registration::Held, 1)));
        assert!(!word.is_due(&asked(Registration::Unasked, 1)));
        assert!(!word.is_due(&asked(Registration::TakenOff, 1)));
        let unread = Asked {
            program: None,
            ..asked(Registration::Held, 1)
        };
        assert!(!word.is_due(&unread));
    }

    #[test]
    fn a_node_that_carried_no_answer_is_asked_again_and_each_reason_is_told_once() {
        let now = asked(Registration::Held, 1);
        let away = || Err(Error::Client(node_client::Error::Closed));
        let mut word = Word::default();
        assert!(word.answered(now, away()).is_some());
        assert!(word.answered(now, away()).is_none());
        assert!(word.is_due(&now));
        assert!(word.answered(now, refused()).is_some());
        assert!(!word.is_due(&now));
        assert!(word.answered(now, Ok(true)).is_none());
    }
}
