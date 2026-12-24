// What this node tells of itself in its own valset member record, read at start and at each epoch:
// that it reads stated frames, naming to the mesh every member that says the same, and what it runs.
// What the validators program does not answer is said once, and again only when its answer changes.

use std::sync::Arc;

use abi::carrier::valset::{Act, Answer, Read};
use abi::{Origin, Refusal, carrier, reason};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use commonware_p2p::authenticated::lookup::Declared;
use host::Layer;
use node::{Frame, Preconfirm, Signing as _, Source, Taken};

use crate::{Context, Daemon, Result, offload};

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

pub(crate) async fn speaking<E: Context>(daemon: Arc<Daemon<E>>, declared: Declared<PublicKey>) {
    if daemon.forked() {
        return;
    }
    let mut tips = daemon.tips.subscribe();
    let mut epoch = None;
    let mut unanswered = Unanswered::default();
    loop {
        let now = daemon.network.epoch_after(*tips.borrow_and_update());
        if epoch != Some(now) {
            epoch = Some(now);
            hear(&daemon, &declared, &mut unanswered.speaking).await;
            says_what_it_runs(&daemon, &mut unanswered.runs).await;
        }
        if tips.changed().await.is_err() {
            return;
        }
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

async fn says_what_it_runs<E: Context>(daemon: &Daemon<E>, said: &mut Option<Refusal>) {
    let runs = node_home::adopted::runs(host::protocol::CURRENT);
    let key = daemon.identity.to_vec();
    let refusal = match read(daemon, Read::Runs { key }).await {
        Ok(Ok(Answer::Runs(told))) => {
            *said = None;
            if told.as_ref() != Some(&runs) {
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
