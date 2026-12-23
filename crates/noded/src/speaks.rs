// What this node's links speak: it declares in its own valset member record that it reads stated
// frames, and names to the mesh every member that declares the same, at start and at each epoch.

use std::sync::Arc;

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
    loop {
        let now = daemon.network.epoch_after(*tips.borrow_and_update());
        if epoch != Some(now) {
            epoch = Some(now);
            hear(&daemon, &declared).await;
        }
        if tips.changed().await.is_err() {
            return;
        }
    }
}

async fn hear<E: Context>(daemon: &Daemon<E>, declared: &Declared<PublicKey>) {
    let speaking = match read(daemon).await {
        Ok(Ok(speaking)) => speaking,
        Ok(Err(refusal)) => {
            tracing::info!(
                target: TARGET,
                event = "speaking_unanswered",
                reason = %refusal.reason,
                sentence = %refusal.sentence,
                "the validators program does not say which members read stated frames; every link stays unstated"
            );
            return;
        }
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
    let Heard { speakers, declares } = heard(&speaking, &daemon.identity);
    declared.declare(speakers);
    if declares {
        declare(daemon).await;
    }
}

async fn read<E: Context>(daemon: &Daemon<E>) -> Result<std::result::Result<Speaking, Refusal>> {
    let view = daemon.view()?;
    let time = daemon.now();
    let asked = abi::encode(&carrier::Read::Valset(carrier::valset::Read::Speaking));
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
        carrier::Answer::Valset(carrier::valset::Answer::Speaking(speaking)) => Ok(speaking),
        _ => Err(Refusal::new(
            reason::INVALID_INPUT,
            "the validators program answered Speaking with another answer",
        )),
    }))
}

async fn declare<E: Context>(daemon: &Daemon<E>) {
    let frame = match declaration(daemon) {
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
    match daemon
        .submit(frame.clone(), Source::Client, Preconfirm::Off)
        .await
    {
        Ok(Ok(Taken::New(_))) => {
            daemon.relay.send([bytes::Bytes::from(frame)]);
            tracing::info!(
                target: TARGET,
                event = "declared",
                speaks = STATED,
                "the node declared in its member record that it reads stated frames"
            );
        }
        Ok(Ok(Taken::Held(_))) => {}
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

fn declaration<E: Context>(daemon: &Daemon<E>) -> Result<Vec<u8>> {
    let view = daemon.view()?;
    let act = carrier::Act::Valset(carrier::valset::Act::Declare {
        speaks: vec![STATED.to_owned()],
    });
    Ok(Frame::sign(
        &daemon.key,
        &daemon.descriptor.id(),
        view.tip(),
        None,
        carrier::PROGRAM,
        abi::encode(&act),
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
