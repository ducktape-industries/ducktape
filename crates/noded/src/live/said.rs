//! What a peer says over the live lane for an account: a track it publishes, or one of ours it
//! asks for, and the voice saying it. A peer speaks for its own key; for anyone else it shows a
//! proof this node checks itself.

use std::ops::RangeInclusive;
use std::sync::Arc;

use commonware_cryptography::ed25519::PublicKey;
use keyscheme::KeyScheme;
use live_wire::{
    Account, CARRIED_NAMESPACE, Forward, ListenerId, Mode, NAMESPACE, Priority, RequestId, Scheme,
    Speaker, Track, carried_preimage, proof_preimage,
};

use super::grants::Act;
use super::table::Dirty;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Voice {
    /// The peer's own key, which acts as the account it names, if it names one.
    Own(Option<Account>),
    For(Speaker),
}

impl Voice {
    /// Whether the proof holds for `from`, the peer that says it. A key that is no member
    /// speaks for itself alone.
    pub fn authentic(&self, chain: &[u8; 32], from: &PublicKey, member: bool) -> bool {
        match self {
            Voice::Own(_) => true,
            Voice::For(speaker) => member && proven(speaker, chain, from),
        }
    }

    /// Whether what a block moved could change the account this voice speaks as.
    pub fn moved_by(&self, dirty: &Dirty) -> bool {
        match self {
            Voice::Own(_) | Voice::For(Speaker::Client { .. }) => dirty.identity,
            Voice::For(Speaker::Guest { .. }) => dirty.identity || dirty.links,
            Voice::For(Speaker::Leader) => dirty.identity || dirty.sessions,
        }
    }
}

/// Whether the statement a speaker shows is signed for `node`, the one it lets speak for it. A
/// leader shows none: the sessions role names it.
pub fn proven(speaker: &Speaker, chain: &[u8; 32], node: &PublicKey) -> bool {
    match speaker {
        Speaker::Client {
            scheme,
            key,
            nonce,
            signature,
        } => {
            let preimage = proof_preimage(chain, node.as_ref(), nonce, key);
            signed(*scheme, key, NAMESPACE, &preimage, signature)
        }
        Speaker::Guest {
            network,
            account,
            carrier,
            signature,
        } => {
            let preimage = carried_preimage(chain, node.as_ref(), network, *account);
            signed(
                Scheme::Ed25519,
                carrier,
                CARRIED_NAMESPACE,
                &preimage,
                signature,
            )
        }
        Speaker::Leader => true,
    }
}

fn signed(scheme: Scheme, key: &[u8], namespace: &[u8], preimage: &[u8], signature: &[u8]) -> bool {
    KeyScheme::from_scheme(scheme).is_some_and(|scheme| {
        scheme.pubkey_wellformed(key) && scheme.verify(key, namespace, preimage, signature)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    Announce { mode: Mode, priority: Priority },
    Ask { request: RequestId },
}

/// What one word is about: a track the peer publishes, or one it asks us for, for itself or for
/// a listener of its own. A peer may publish a track by a name it still asks us for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Topic {
    pub act: Act,
    pub track: Track,
    pub listener: Option<ListenerId>,
}

impl Topic {
    pub fn announce(track: Track) -> Topic {
        Topic {
            act: Act::Publish,
            track,
            listener: None,
        }
    }

    pub fn ask(track: Track, listener: Option<ListenerId>) -> Topic {
        Topic {
            act: Act::Subscribe,
            track,
            listener,
        }
    }

    /// Everything a peer asks of `track`: its own ask, and each listener's.
    pub fn asks(track: &Track) -> RangeInclusive<Topic> {
        Topic::ask(track.clone(), None)..=Topic::ask(track.clone(), Some(ListenerId::MAX))
    }
}

#[derive(Clone, Debug)]
pub struct Said {
    pub topic: Topic,
    pub word: Word,
    pub voice: Arc<Voice>,
}

/// What a peer's message is: a word said for an account, or anything else it tells a node.
pub enum Told {
    Word(Said),
    /// A track of a mode this build can't carry, which is not up here.
    Uncarried,
    Other(Forward),
}

impl Told {
    pub fn of(forward: Forward) -> Told {
        let (topic, word, voice) = match forward {
            Forward::Announce {
                mode: Mode::Other(_),
                up: true,
                ..
            }
            | Forward::AnnounceFor {
                mode: Mode::Other(_),
                ..
            } => return Told::Uncarried,
            Forward::Announce {
                track,
                by,
                mode,
                priority,
                up: true,
            } => (
                Topic::announce(track),
                Word::Announce { mode, priority },
                Voice::Own(Some(by)),
            ),
            Forward::AnnounceFor {
                track,
                mode,
                priority,
                speaker,
            } => (
                Topic::announce(track),
                Word::Announce { mode, priority },
                Voice::For(speaker),
            ),
            Forward::Subscribe { request, track } => (
                Topic::ask(track, None),
                Word::Ask { request },
                Voice::Own(None),
            ),
            Forward::SubscribeFor {
                request,
                track,
                listener,
                speaker,
            } => (
                Topic::ask(track, Some(listener)),
                Word::Ask { request },
                Voice::For(speaker),
            ),
            other => return Told::Other(other),
        };
        Told::Word(Said {
            topic,
            word,
            voice: Arc::new(voice),
        })
    }
}
