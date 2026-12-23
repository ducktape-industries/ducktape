//! What nodes say to each other over the live lane for an account: a track published, or one asked
//! for, and the voice saying it. A voice shows a proof the reader checks itself, or it is plain:
//! the peer's own word, which the chain alone bears out or not.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::RangeInclusive;
use std::sync::Arc;

use commonware_cryptography::ed25519::PublicKey;
use keyscheme::KeyScheme;
use live_wire::{
    Account, CARRIED_NAMESPACE, Forward, ListenerId, Mode, NAMESPACE, Priority, RequestId, Scheme,
    Speaker, Track, carried_preimage, proof_preimage,
};

use super::grants::{Act, Rows, Whose};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Voice {
    /// The peer's word alone, for the account it names, if it names one.
    Plain(Option<Account>),
    For(Speaker),
}

/// Whom the chain bears a peer's word out for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Borne {
    By(Account),
    /// Someone behind the peer, whom an ask in the plain words does not name.
    Unnamed,
    No(&'static str),
}

/// How a node says whom it speaks for: with the proof it holds, or as a node that reads none
/// is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wording {
    Proven,
    Plain,
}

/// One thing told to other nodes, in each wording.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words {
    pub proven: Vec<Forward>,
    pub plain: Vec<Forward>,
}

impl Words {
    pub fn alike(forward: Forward) -> Words {
        Words {
            proven: vec![forward.clone()],
            plain: vec![forward],
        }
    }

    pub fn read(&self, wording: Wording) -> &[Forward] {
        match wording {
            Wording::Proven => &self.proven,
            Wording::Plain => &self.plain,
        }
    }
}

impl Voice {
    /// Whether the proof holds for `from`, the peer that says it. A key that is no member
    /// speaks for itself alone.
    pub fn authentic(&self, chain: &[u8; 32], from: &PublicKey, member: bool) -> bool {
        match self {
            Voice::Plain(_) => true,
            Voice::For(speaker) => member && proven(speaker, chain, from),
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

/// What the chain says of a word, and what of it would have to move for it to say otherwise: the
/// grants the room's program writes for those it `decides` by, and the rows it was read from.
#[derive(Clone, Debug)]
pub struct Judged {
    pub borne: Borne,
    pub decides: Whose,
    pub rows: Rows,
}

impl Judged {
    pub fn for_good(borne: Borne) -> Judged {
        Judged {
            borne,
            decides: Whose::Accounts(BTreeSet::new()),
            rows: Rows::read(host::ReadSet::default()),
        }
    }
}

/// A peer's word as it stands, whether or not the chain bears it out now.
#[derive(Clone, Debug)]
pub struct Standing {
    pub word: Word,
    pub voice: Arc<Voice>,
    /// Said as a member: it falls with the membership.
    pub member: bool,
    pub judged: Judged,
}

impl Standing {
    fn own_ask(&self, topic: &Topic) -> Option<RequestId> {
        match (self.word, topic.listener) {
            (Word::Ask { request }, None) => Some(request),
            (Word::Ask { .. }, Some(_)) | (Word::Announce { .. }, _) => None,
        }
    }
}

/// Every word peers said and did not take back: by its peer, by the room and the track it is
/// about, and, for a track a node asks for itself, by its request.
#[derive(Default)]
pub struct Standings {
    said: HashMap<PublicKey, BTreeMap<Topic, Standing>>,
    about: BTreeMap<Topic, BTreeSet<PublicKey>>,
    own_asks: HashMap<(PublicKey, RequestId), Track>,
}

impl Standings {
    pub fn stand(&mut self, peer: PublicKey, topic: Topic, standing: Standing) {
        self.forget(&peer, &topic);
        if let Some(request) = standing.own_ask(&topic) {
            let asked = (peer.clone(), request);
            self.own_asks.insert(asked, topic.track.clone());
        }
        let peers = self.about.entry(topic.clone()).or_default();
        peers.insert(peer.clone());
        self.said.entry(peer).or_default().insert(topic, standing);
    }

    pub fn forget(&mut self, peer: &PublicKey, topic: &Topic) {
        let Some(said) = self.said.get_mut(peer) else {
            return;
        };
        let Some(standing) = said.remove(topic) else {
            return;
        };
        if said.is_empty() {
            self.said.remove(peer);
        }
        if let Some(peers) = self.about.get_mut(topic) {
            peers.remove(peer);
            if peers.is_empty() {
                self.about.remove(topic);
            }
        }
        if let Some(request) = standing.own_ask(topic) {
            let asked = (peer.clone(), request);
            let names_it = self.own_asks.get(&asked) == Some(&topic.track);
            if names_it {
                self.own_asks.remove(&asked);
            }
        }
    }

    pub fn get(&self, peer: &PublicKey, topic: &Topic) -> Option<&Standing> {
        self.said.get(peer)?.get(topic)
    }

    pub fn get_mut(&mut self, peer: &PublicKey, topic: &Topic) -> Option<&mut Standing> {
        self.said.get_mut(peer)?.get_mut(topic)
    }

    pub fn of(&self, peer: &PublicKey) -> impl Iterator<Item = (&Topic, &Standing)> {
        self.said.get(peer).into_iter().flatten()
    }

    pub fn asks_of(
        &self,
        peer: &PublicKey,
        track: &Track,
    ) -> impl Iterator<Item = (&Topic, &Standing)> {
        let said = self.said.get(peer).into_iter();
        said.flat_map(|said| said.range(Topic::asks(track)))
    }

    pub fn own_ask(&self, peer: &PublicKey, request: RequestId) -> Option<Topic> {
        let track = self.own_asks.get(&(peer.clone(), request))?;
        Some(Topic::ask(track.clone(), None))
    }

    pub fn asked(&self, track: &Track) -> Vec<(PublicKey, Topic)> {
        let asks = self.about.range(Topic::asks(track));
        asks.flat_map(|(topic, peers)| peers.iter().map(|peer| (peer.clone(), topic.clone())))
            .collect()
    }

    pub fn in_room<'a>(
        &'a self,
        room: &'a str,
    ) -> impl Iterator<Item = (&'a PublicKey, &'a Topic)> {
        let acts = [Act::Publish, Act::Subscribe].into_iter();
        let topics = acts.flat_map(move |act| {
            let first = Topic {
                act,
                track: Track {
                    namespace: room.to_owned(),
                    name: String::new(),
                },
                listener: None,
            };
            let from = self.about.range(first..);
            from.take_while(move |(topic, _)| {
                let same_act = topic.act == act;
                same_act && topic.track.namespace == room
            })
        });
        topics.flat_map(|(topic, peers)| peers.iter().map(move |peer| (peer, topic)))
    }

    pub fn rooms(&self) -> impl Iterator<Item = &String> {
        self.about.keys().map(|topic| &topic.track.namespace)
    }

    pub fn peers(&self) -> impl Iterator<Item = &PublicKey> {
        self.said.keys()
    }

    pub fn reading(&self, moved: impl Fn(&Rows) -> bool) -> BTreeSet<(PublicKey, Topic)> {
        let mut found = BTreeSet::new();
        for (peer, said) in &self.said {
            for (topic, standing) in said {
                if moved(&standing.judged.rows) {
                    found.insert((peer.clone(), topic.clone()));
                }
            }
        }
        found
    }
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
                Voice::Plain(Some(by)),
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
                Voice::Plain(None),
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
