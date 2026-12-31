// What this node tells of itself in its own valset member record: at each epoch, that it reads stated
// frames, naming to the mesh every member that says the same; that the network's link finds it, for as
// long as a coordinator the network lists takes its card; that it tells no browser where it is, while a
// member is registered at a web address; and what it runs, once it did its work here,
// with the block it had caught up to: once, and again each time the network waits for that word to seat it
// as a validator. What the validators program does not answer is said once, and again when its answer
// changes.

use std::sync::Arc;

use abi::carrier::Runs;
use abi::carrier::valset::{Act, Answer, BROWSERS_BY_ADDRESS, FOUND_BY_LINK, Read};
use abi::open::Open;
use abi::{Origin, Refusal, carrier, reason};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use commonware_p2p::authenticated::lookup::Declared;
use host::Layer;
use node::{Frame, Preconfirm, Signing as _, Taken};
use node_home::adopted::{self, Role, Tells, moves};

use crate::leaving::Word;
use crate::{Context, Daemon, Result, Workspace, offload};

const TARGET: &str = "ducktape::speaks";

const STATED: &str = "stated-frames";

type Speaking = Vec<(Vec<u8>, Vec<String>)>;

/// Whether the record of `key` declares `name`.
pub(crate) fn declares(speaking: &Speaking, key: &[u8], name: &str) -> bool {
    let mut named = speaking.iter().filter(|(of, _)| of.as_slice() == key);
    named.any(|(_, speaks)| speaks.iter().any(|told| told == name))
}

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
    declares: Option<Vec<String>>,
}

/// What holds of the network now, none where nobody has said.
#[derive(Clone, Copy, Debug, Default)]
struct Holds {
    found: Option<bool>,
    has_a_web_address: Option<bool>,
}

/// What this node is to declare, or none where its record says it already. What nobody has said yet, such
/// as a coordinator whether it took the card, stays as it was declared, and a name of a later build goes.
fn undeclared(told: &[String], holds: Holds) -> Option<Vec<String>> {
    let is_told = |name: &str| told.iter().any(|told| told == name);
    let stands = |name, now: Option<bool>| now.unwrap_or_else(|| is_told(name)).then_some(name);
    let speaks = [
        stands(BROWSERS_BY_ADDRESS, holds.has_a_web_address),
        stands(FOUND_BY_LINK, holds.found),
        Some(STATED),
    ];
    let speaks: Vec<&str> = speaks.into_iter().flatten().collect();
    let is_declared = told.len() == speaks.len() && speaks.iter().all(|name| is_told(name));
    (!is_declared).then(|| speaks.into_iter().map(str::to_owned).collect())
}

fn heard(speaking: &Speaking, me: &[u8], holds: Holds) -> Heard {
    let stated = |speaks: &[String]| speaks.iter().any(|name| name == STATED);
    let speakers = speaking
        .iter()
        .filter(|(_, speaks)| stated(speaks))
        .filter_map(|(key, _)| PublicKey::decode(Copying(key.as_slice())).ok())
        .collect();
    let mine = speaking.iter().find(|(key, _)| key.as_slice() == me);
    let told = mine.map(|(_, speaks)| speaks.as_slice());
    Heard {
        speakers,
        declares: undeclared(told.unwrap_or_default(), holds),
    }
}

/// This node reads its record once an epoch and each time one of these moves, and tells what the
/// record lacks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Says {
    leaves: Option<Word>,
    /// The block from which on the network waits for its word that it caught up.
    awaited: Option<u64>,
    /// The block it had applied as it heard a quorum of the validators sign it, since then.
    caught_up: Option<u64>,
}

impl Says {
    fn next(self, tip: u64, leaves: Option<Word>, awaited: Option<u64>, is_signed: bool) -> Says {
        let stands = self.caught_up.filter(|_| self.awaited == awaited);
        let counts = is_signed && awaited.is_none_or(|since| tip >= since);
        Says {
            leaves,
            awaited,
            caught_up: stands.or(counts.then_some(tip)),
        }
    }

    /// The word its record is to hold where it holds `told`.
    fn caught_up(&self, told: Option<u64>) -> Option<u64> {
        let is_waited_for = self.awaited.is_some_and(|since| told < Some(since));
        match told {
            Some(told) if !is_waited_for => Some(told),
            _ => self.caught_up.or(told),
        }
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
    let mut found = daemon.found.subscribe();
    let mut votes = daemon.votes.changes();
    let mut work = Work {
        opened_at: *tips.borrow(),
        is_validator: true,
        done: false,
    };
    let mut heard_at = None;
    let mut says = Says::default();
    let mut told = None;
    let mut unanswered = Unanswered::default();
    loop {
        let tip = *tips.borrow_and_update();
        let is_found = *found.borrow_and_update();
        votes.mark_unchanged();
        let is_signed = daemon.votes.a_quorum_signed(tip);
        let awaited = daemon.awaited().unwrap_or(says.awaited);
        says = says.next(tip, *leaves.borrow_and_update(), awaited, is_signed);
        let now = daemon.network.epoch_after(tip);
        let is_to_hear = heard_at != Some((now, is_found));
        if is_to_hear {
            heard_at = Some((now, is_found));
            told = None;
            hear(&daemon, &declared, is_found, &mut unanswered.speaking).await;
            work.is_validator = daemon.validates(now).unwrap_or(true);
        }
        let just_did_its_work = work.is_done_now(&daemon, tip);
        if just_did_its_work {
            keeps_that_it_works(&workspace);
        }
        let is_owed = told != Some(says) && work.can_be_told(&daemon);
        if is_owed {
            told = Some(says);
            says_what_it_runs(&daemon, &workspace, says, &mut unanswered.runs).await;
        }
        let listens = says.caught_up.is_none();
        let ended = tokio::select! {
            moved = tips.changed() => moved.is_err(),
            moved = leaves.changed() => moved.is_err(),
            moved = found.changed() => moved.is_err(),
            moved = votes.changed(), if listens => moved.is_err(),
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
    found: Option<bool>,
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
    let holds = Holds {
        found,
        has_a_web_address: has_a_web_address(daemon).await,
    };
    let Heard { speakers, declares } = heard(&speaking, &daemon.identity, holds);
    declared.declare(speakers);
    if let Some(speaks) = declares {
        tell(daemon, Act::Declare { speaks }).await;
    }
}

async fn has_a_web_address<E: Context>(daemon: &Daemon<E>) -> Option<bool> {
    match read(daemon, Read::Members).await {
        Ok(Ok(Answer::Members(members))) => Some(seating::has_a_web_address(&members)),
        unread => {
            tracing::warn!(
                target: TARGET,
                event = "members_unread",
                ?unread,
                "the node could not read whether a member has a web address"
            );
            None
        }
    }
}

async fn says_what_it_runs<E: Context>(
    daemon: &Daemon<E>,
    workspace: &Workspace,
    says: Says,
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
    let key = daemon.identity.to_vec();
    let refusal = match read(daemon, Read::Runs { key }).await {
        Ok(Ok(Answer::Runs(told))) => {
            *said = None;
            let before = told.as_ref().and_then(Open::read);
            let tells = Tells {
                leaves: says.leaves.map(|word| word.decision),
                went_back,
                starts_again: false,
                caught_up: says.caught_up(before.and_then(|before| before.caught_up.0)),
                ..Tells::default()
            };
            let runs = adopted::runs(host::protocol::CURRENT, tells);
            if is_untold(told.as_ref(), &runs, says.leaves) {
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
    match daemon.submit(frame, Preconfirm::Off).await {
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
            heard(&speaking, me.as_ref(), Holds::default()),
            Heard {
                speakers: vec![key(1)],
                declares: Some(vec![STATED.to_owned()]),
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
        let runs = |leaves| {
            let tells = Tells {
                leaves,
                ..Tells::default()
            };
            adopted::runs(9, tells)
        };
        let (goes_on, leaves) = (runs(None), runs(Some(2)));
        assert!(is_untold(None, &goes_on, None));
        assert!(!is_untold(Some(&goes_on), &goes_on, None));
        assert!(is_untold(Some(&goes_on), &leaves, word(false)));
        assert!(is_untold(Some(&leaves), &leaves, word(false)));
        assert!(!is_untold(Some(&leaves), &leaves, word(true)));
        assert!(is_untold(Some(&leaves), &goes_on, None));
    }

    #[test]
    fn a_node_says_once_that_it_caught_up_and_again_each_time_the_network_waits_for_it() {
        let unheard = Says::default().next(7, None, None, false);
        assert_eq!(unheard.caught_up(None), None, "it heard no quorum yet");
        let follows = unheard.next(8, None, None, true);
        assert_eq!(follows.caught_up(None), Some(8));
        let later = follows.next(9, None, None, true);
        assert_eq!(later, follows, "nothing new to say at the next block");
        assert_eq!(later.caught_up(Some(3)), Some(3), "its record stands");

        let waited_for = later.next(40, None, Some(40), false);
        assert_eq!(waited_for.caught_up(Some(8)), Some(8), "it says nothing");
        let answers = waited_for.next(41, None, Some(40), true);
        assert_eq!(answers.caught_up(Some(8)), Some(41));
        assert_eq!(answers.caught_up(Some(41)), Some(41));
        let again = answers.next(50, None, Some(50), true);
        assert_eq!(again.caught_up(Some(41)), Some(50));
        let seated = again.next(51, None, None, true);
        assert_eq!(seated.caught_up(Some(50)), Some(50));
    }

    #[test]
    fn a_word_from_before_the_network_waits_for_it_answers_nothing() {
        let early = Says::default().next(39, None, Some(40), true);
        assert_eq!(early.caught_up, None);
        assert_eq!(early.next(40, None, Some(40), true).caught_up, Some(40));
    }

    #[test]
    fn a_node_declares_what_its_record_does_not_say_and_nothing_more() {
        let of = |names: &[&str]| -> Vec<String> { names.iter().map(|&n| n.to_owned()).collect() };
        let both = [FOUND_BY_LINK, STATED];
        for (told, found, declares) in [
            (of(&[]), None, Some(of(&[STATED]))),
            (of(&[STATED]), None, None),
            (of(&[STATED]), Some(false), None),
            (of(&[STATED]), Some(true), Some(of(&both))),
            (of(&both), Some(true), None),
            (of(&both), None, None),
            (of(&both), Some(false), Some(of(&[STATED]))),
            (of(&[STATED, "of-a-later-build"]), None, Some(of(&[STATED]))),
        ] {
            let holds = Holds {
                found,
                ..Holds::default()
            };
            assert_eq!(undeclared(&told, holds), declares, "{told:?}");
        }
    }

    #[test]
    fn a_node_declares_while_a_member_has_a_web_address_that_it_leads_no_browser_to_itself() {
        let of = |names: &[&str]| -> Vec<String> { names.iter().map(|&n| n.to_owned()).collect() };
        let said = [BROWSERS_BY_ADDRESS, STATED];
        let all = [BROWSERS_BY_ADDRESS, FOUND_BY_LINK, STATED];
        for (told, has_a_web_address, declares) in [
            (of(&[STATED]), Some(true), Some(of(&said))),
            (of(&[FOUND_BY_LINK, STATED]), Some(true), Some(of(&all))),
            (of(&said), Some(true), None),
            (of(&said), None, None),
            (of(&said), Some(false), Some(of(&[STATED]))),
            (of(&all), Some(false), Some(of(&[FOUND_BY_LINK, STATED]))),
        ] {
            let holds = Holds {
                has_a_web_address,
                ..Holds::default()
            };
            assert_eq!(undeclared(&told, holds), declares, "{told:?}");
        }
    }
}
