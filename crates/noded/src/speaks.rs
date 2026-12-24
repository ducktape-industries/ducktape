// What this node tells of itself in its own valset member record: at each epoch, that it reads stated
// frames, naming to the mesh every member that says the same; and what it runs, once it did its work
// here. What the validators program does not answer is said once, and again when its answer changes.

use std::sync::Arc;

use abi::carrier::Runs;
use abi::carrier::valset::{Act, Answer, Read};
use abi::open::Open;
use abi::{Origin, Refusal, carrier, reason};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use commonware_p2p::authenticated::lookup::Declared;
use host::Layer;
use node::{Frame, Preconfirm, Signing as _, Source, Taken};
use node_home::adopted::{self, Role, moves};

use crate::leaving::Word;
use crate::{Context, Daemon, Result, Workspace, offload};

const TARGET: &str = "ducktape::speaks";

pub(crate) const STATED: &str = "stated-frames";

type Speaking = Vec<(Vec<u8>, Vec<String>)>;

#[derive(Default)]
struct Unanswered {
    speaking: Option<Refusal>,
    runs: Option<Refusal>,
}

fn unsaid(said: &mut Option<Refusal>, refusal: Refusal) -> Option<&Refusal> {
    let again = said.as_ref() == Some(&refusal);
    let refusal: &Refusal = said.insert(refusal);
    (!again).then_some(refusal)
}

#[derive(Debug, PartialEq, Eq)]
struct Heard {
    speakers: Vec<PublicKey>,
    declares: bool,
}

fn heard(speaking: &Speaking, me: &[u8]) -> Heard {
    let stated = |speaks: &[String]| speaks.iter().any(|name| name == STATED);
    let speakers = speaking
        .iter()
        .filter(|(_, speaks)| stated(speaks))
        .filter_map(|(key, _)| PublicKey::decode(Copying(key.as_slice())).ok())
        .collect();
    let declared = speaking
        .iter()
        .any(|(key, speaks)| key.as_slice() == me && stated(speaks));
    Heard {
        speakers,
        declares: !declared,
    }
}

pub(crate) async fn speaking<E: Context>(
    daemon: Arc<Daemon<E>>,
    declared: Declared<PublicKey>,
    workspace: Workspace,
) {
    if daemon.forked() {
        return;
    }
    let mut tips = daemon.tips.subscribe();
    let mut leaves = daemon.leaves.subscribe();
    let mut work = Work {
        opened_at: *tips.borrow(),
        is_validator: true,
        done: false,
    };
    let mut epoch = None;
    let mut told = None;
    let mut unanswered = Unanswered::default();
    loop {
        let tip = *tips.borrow_and_update();
        let leaves_for = *leaves.borrow_and_update();
        let now = daemon.network.epoch_after(tip);
        let is_a_new_epoch = epoch != Some(now);
        if is_a_new_epoch {
            epoch = Some(now);
            told = None;
            hear(&daemon, &declared, &mut unanswered.speaking).await;
            work.is_validator = daemon.validates(now).unwrap_or(true);
        }
        let just_did_its_work = work.is_done_now(&daemon, tip);
        if just_did_its_work {
            keeps_that_it_works(&workspace);
        }
        let is_owed = told != Some(leaves_for) && work.can_be_told(&daemon);
        if is_owed {
            told = Some(leaves_for);
            says_what_it_runs(&daemon, &workspace, leaves_for, &mut unanswered.runs).await;
        }
        let ended = tokio::select! {
            moved = tips.changed() => moved.is_err(),
            moved = leaves.changed() => moved.is_err(),
        };
        if ended {
            return;
        }
    }
}

struct Work {
    opened_at: u64,
    is_validator: bool,
    done: bool,
}

impl Work {
    fn is_done_now<E: Context>(&mut self, daemon: &Daemon<E>, tip: u64) -> bool {
        if self.done {
            return false;
        }
        self.done = match self.is_validator {
            true => daemon.votes.signs(&daemon.identity),
            false => tip > self.opened_at,
        };
        self.done
    }

    fn can_be_told<E: Context>(&self, daemon: &Daemon<E>) -> bool {
        let is_linked = || daemon.votes.knows_the_others(daemon.context.current());
        self.done && (!self.is_validator || is_linked())
    }
}

fn keeps_that_it_works(workspace: &Workspace) {
    if let Err(error) = moves::works(workspace.dir(), Role::Node) {
        tracing::error!(
            target: TARGET,
            event = "core_unmarked",
            %error,
            "the workspace does not keep that this core works here, so its next start runs the one before"
        );
    }
}

async fn hear<E: Context>(
    daemon: &Daemon<E>,
    declared: &Declared<PublicKey>,
    said: &mut Option<Refusal>,
) {
    let speaking = match read(daemon, Read::Speaking).await {
        Ok(Ok(Answer::Speaking(speaking))) => Ok(speaking),
        Ok(Ok(_)) => Err(mismatched("Speaking")),
        Ok(Err(refusal)) => Err(refusal),
        Err(error) => {
            tracing::warn!(
                target: TARGET,
                event = "speaking_unread",
                %error,
                "the node could not read which members read stated frames"
            );
            return;
        }
    };
    let speaking = match speaking {
        Ok(speaking) => speaking,
        Err(refusal) => {
            if let Some(refusal) = unsaid(said, refusal) {
                tracing::info!(
                    target: TARGET,
                    event = "speaking_unanswered",
                    reason = %refusal.reason,
                    sentence = %refusal.sentence,
                    "the validators program does not say which members read stated frames; every link stays unstated"
                );
            }
            return;
        }
    };
    *said = None;
    let Heard { speakers, declares } = heard(&speaking, &daemon.identity);
    declared.declare(speakers);
    if declares {
        tell(
            daemon,
            Act::Declare {
                speaks: vec![STATED.to_owned()],
            },
        )
        .await;
    }
}

async fn says_what_it_runs<E: Context>(
    daemon: &Daemon<E>,
    workspace: &Workspace,
    leaves: Option<Word>,
    said: &mut Option<Refusal>,
) {
    let went_back = moves::went_back(workspace.dir(), Role::Node).unwrap_or_else(|error| {
        tracing::warn!(
            target: TARGET,
            event = "moves_unread",
            %error,
            "the workspace does not say which core it went back from"
        );
        None
    });
    let decision = leaves.map(|word| word.decision);
    let runs = adopted::runs(host::protocol::CURRENT, decision, went_back);
    let key = daemon.identity.to_vec();
    let refusal = match read(daemon, Read::Runs { key }).await {
        Ok(Ok(Answer::Runs(told))) => {
            *said = None;
            if is_untold(told.as_ref(), &runs, leaves) {
                tell(daemon, Act::Runs(runs)).await;
            }
            return;
        }
        Ok(Ok(_)) => mismatched("Runs"),
        Ok(Err(refusal)) => refusal,
        Err(error) => {
            tracing::warn!(
                target: TARGET,
                event = "version_unread",
                %error,
                "the node could not read what its network records it runs"
            );
            return;
        }
    };
    let Some(refusal) = unsaid(said, refusal) else {
        return;
    };
    let network = &daemon.descriptor.network;
    tracing::info!(
        target: TARGET,
        event = "version_untold",
        network,
        version = node_home::build_version(),
        why = %refusal.sentence,
        "{network} does not record yet which version each computer runs; this node works as before and is recorded once {network}'s version and its validators program take it"
    );
}

fn is_untold(told: Option<&Open<Runs>>, runs: &Open<Runs>, leaves: Option<Word>) -> bool {
    let waits_to_be_listed = leaves.is_some_and(|word| !word.stands);
    told != Some(runs) || waits_to_be_listed
}

fn mismatched(read: &str) -> Refusal {
    Refusal::new(
        reason::INVALID_INPUT,
        format!("the validators program answered {read} with another answer"),
    )
}

async fn read<E: Context>(
    daemon: &Daemon<E>,
    read: Read,
) -> Result<std::result::Result<Answer, Refusal>> {
    let view = daemon.view()?;
    let time = daemon.now();
    let asked = abi::encode(&carrier::Read::Valset(read));
    let answer = offload(move || {
        let source = view.source();
        tokio::runtime::Handle::current().block_on(source.query(
            Layer::Confirmed,
            time,
            Origin::System,
            carrier::PROGRAM,
            asked,
        ))
    })
    .await??;
    Ok(answer.and_then(|bytes| match abi::decode(&bytes)? {
        carrier::Answer::Valset(answer) => Ok(answer),
        other => Err(Refusal::new(
            reason::INVALID_INPUT,
            format!("a read of the validators program was answered {other:?}"),
        )),
    }))
}

async fn tell<E: Context>(daemon: &Daemon<E>, act: Act) {
    let told = format!("{act:?}");
    let frame = match declaration(daemon, act) {
        Ok(frame) => frame,
        Err(error) => {
            tracing::warn!(
                target: TARGET,
                event = "declaration_unsigned",
                %error,
                "the node could not anchor its declaration"
            );
            return;
        }
    };
    match daemon.submit(frame, Source::Client, Preconfirm::Off).await {
        Ok(Ok(Taken::New(_))) => {
            tracing::info!(
                target: TARGET,
                event = "declared",
                told,
                "the node told of itself in its member record"
            );
        }
        Ok(Ok(Taken::Held(_) | Taken::Unanchored)) => {}
        Ok(Err(refusal)) => tracing::warn!(
            target: TARGET,
            event = "declaration_refused",
            reason = %refusal.reason,
            sentence = %refusal.sentence,
            "the node's declaration was refused; it declares again at the next epoch"
        ),
        Err(error) => tracing::warn!(
            target: TARGET,
            event = "declaration_unsent",
            %error,
            "the node could not submit its declaration; it declares again at the next epoch"
        ),
    }
}

fn declaration<E: Context>(daemon: &Daemon<E>, act: Act) -> Result<Vec<u8>> {
    let view = daemon.view()?;
    Ok(Frame::sign(
        &daemon.key,
        &daemon.descriptor.id(),
        view.tip(),
        None,
        carrier::PROGRAM,
        abi::encode(&carrier::Act::Valset(act)),
    )
    .encode())
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;

    use super::*;

    fn key(seed: u64) -> PublicKey {
        PrivateKey::from_seed(seed).public_key()
    }

    #[test]
    fn what_the_validators_program_does_not_answer_is_said_once_until_its_answer_changes() {
        let runs = |version| {
            let sentence = format!("this one runs {version}");
            Refusal::new(reason::UNSUPPORTED, sentence)
        };
        let mut said = None;
        assert_eq!(unsaid(&mut said, runs(3)), Some(&runs(3)));
        for _ in 0..9 {
            assert_eq!(unsaid(&mut said, runs(3)), None);
        }
        assert_eq!(unsaid(&mut said, runs(4)), Some(&runs(4)));
        assert_eq!(unsaid(&mut said, runs(4)), None);
    }

    #[test]
    fn only_members_that_declare_stated_frames_are_named_and_an_undeclared_node_declares() {
        let me = key(0);
        let speaking = vec![
            (key(1).as_ref().to_vec(), vec![STATED.to_owned()]),
            (key(2).as_ref().to_vec(), vec!["stated".to_owned()]),
            (vec![7; 3], vec![STATED.to_owned()]),
        ];
        assert_eq!(
            heard(&speaking, me.as_ref()),
            Heard {
                speakers: vec![key(1)],
                declares: true,
            }
        );
    }

    #[test]
    fn a_word_in_the_nodes_record_that_the_row_does_not_list_is_said_again() {
        let word = |stands| {
            Some(Word {
                decision: 2,
                stands,
            })
        };
        let goes_on = adopted::runs(9, None, None);
        let leaves = adopted::runs(9, Some(2), None);
        assert!(is_untold(None, &goes_on, None));
        assert!(!is_untold(Some(&goes_on), &goes_on, None));
        assert!(is_untold(Some(&goes_on), &leaves, word(false)));
        assert!(is_untold(Some(&leaves), &leaves, word(false)));
        assert!(!is_untold(Some(&leaves), &leaves, word(true)));
        assert!(is_untold(Some(&leaves), &goes_on, None));
    }

    #[test]
    fn a_node_whose_record_declares_stated_frames_declares_nothing_more() {
        let me = key(0);
        let speaking = vec![(me.as_ref().to_vec(), vec![STATED.to_owned()])];
        assert_eq!(
            heard(&speaking, me.as_ref()),
            Heard {
                speakers: vec![me],
                declares: false,
            }
        );
    }
}
