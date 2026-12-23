//! What a led session holds and says: its state ahead of its commits, the objects that carry it on
//! its state track within the relay's bounds (an update longer than an object goes in pieces, a full
//! group ends and the next opens with a keyframe), and the log of each commit within a block's.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use abi::session::{
    Floors, Input, Keyframe, Log, PRECONF_NAMESPACE, Preconf, Session, Signed, Tick, Tip, Update,
    Write, in_turn, take_turn,
};
use abi::{BlobId, Root};
use bytes::Bytes;
use commonware_cryptography::{Signer as _, ed25519};
use live_wire::{Alias, GroupHeader, MAX_GROUP_BYTES, MAX_STREAM_OBJECT};

use crate::live::Inbound;

pub(super) type State = BTreeMap<Vec<u8>, Vec<u8>>;

const PART_HEAD: usize = 6;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TooLarge(pub(super) &'static str);

const PAST_A_GROUP: TooLarge =
    TooLarge("the room's state and one tick are more than one group of a live track holds");
const PAST_A_BLOCK: TooLarge =
    TooLarge("the room's state and one tick are more than one block holds");

pub(super) struct Room {
    session: Session,
    key: ed25519::PrivateKey,
    state: State,
    floors: Floors,
    root: Root,
    tick: u64,
    base: State,
    base_present: BTreeSet<u64>,
    ran: Vec<(Tick, Vec<Write>)>,
    behind: bool,
    track: StateTrack,
}

#[derive(Default)]
struct StateTrack {
    alias: Option<Alias>,
    group: u64,
    objects: u32,
    bytes: usize,
}

impl StateTrack {
    fn fits(&self, objects: &[Bytes]) -> bool {
        let more: usize = objects.iter().map(Bytes::len).sum();
        self.bytes + more <= MAX_GROUP_BYTES
    }

    fn turn(&mut self, alias: Alias, said: &mut Vec<Inbound>) {
        if self.objects == 0 {
            return;
        }
        said.push(Inbound::GroupEnd {
            alias,
            group: self.group,
            complete: true,
        });
        self.group += 1;
        self.objects = 0;
        self.bytes = 0;
    }

    fn say(&mut self, alias: Alias, objects: Vec<Bytes>, said: &mut Vec<Inbound>) {
        for body in objects {
            self.bytes += body.len();
            said.push(Inbound::Object {
                header: GroupHeader {
                    alias,
                    group: self.group,
                },
                object: self.objects,
                body,
            });
            self.objects += 1;
        }
    }
}

fn objects(update: &Update) -> Vec<Bytes> {
    let whole = abi::encode(update);
    if whole.len() <= MAX_STREAM_OBJECT {
        return vec![Bytes::from(whole)];
    }
    let pieces = whole.chunks(MAX_STREAM_OBJECT - PART_HEAD);
    let last = pieces.len() - 1;
    pieces
        .enumerate()
        .map(|(at, bytes)| {
            Bytes::from(abi::encode(&Update::Part {
                last: at == last,
                bytes: bytes.to_vec(),
            }))
        })
        .collect()
}

pub(super) fn applied(state: &mut State, writes: &[Write]) {
    for (key, value) in writes {
        match value {
            Some(value) => state.insert(key.clone(), value.clone()),
            None => state.remove(key),
        };
    }
}

impl Room {
    pub(super) fn new(session: Session, key: ed25519::PrivateKey, state: State, tip: &Tip) -> Room {
        let numbered_since_the_tip = |account: &u64| (*account, tip.next);
        Room {
            session,
            key,
            base: state.clone(),
            base_present: tip.present.iter().copied().collect(),
            state,
            floors: tip.present.iter().map(numbered_since_the_tip).collect(),
            root: tip.root,
            tick: tip.next,
            ran: Vec::new(),
            behind: false,
            track: StateTrack::default(),
        }
    }

    pub(super) fn state(&self) -> &State {
        &self.state
    }

    pub(super) fn holds(&self, account: u64) -> bool {
        self.floors.contains_key(&account)
    }

    pub(super) fn empty(&self) -> bool {
        self.floors.is_empty()
    }

    pub(super) fn gone(&self, up: &BTreeSet<u64>) -> Vec<u64> {
        let present = self.floors.keys();
        present
            .filter(|account| !up.contains(account))
            .copied()
            .collect()
    }

    pub(super) fn in_turn(&self, tick: u64, account: u64, seq: u64) -> bool {
        in_turn(&self.floors, tick, account, seq)
    }

    pub(super) fn tick(&self) -> u64 {
        self.tick
    }

    pub(super) fn behind(&self) -> bool {
        self.behind
    }

    pub(super) fn all_committed(&self) -> bool {
        self.ran.is_empty()
    }

    fn signed<T: borsh::BorshSerialize>(&self, body: T) -> Signed<T> {
        let signature = self.key.sign(PRECONF_NAMESPACE, &abi::encode(&body));
        Signed {
            body,
            key: self.key.public_key().as_ref().to_vec(),
            signature: signature.as_ref().to_vec(),
        }
    }

    pub(super) fn published(&mut self, alias: Alias) -> Result<Vec<Inbound>, TooLarge> {
        self.track.alias = Some(alias);
        self.keyframe()
    }

    pub(super) fn keyframe(&mut self) -> Result<Vec<Inbound>, TooLarge> {
        let mut said = Vec::new();
        let Some(alias) = self.track.alias else {
            return Ok(said);
        };
        self.track.turn(alias, &mut said);
        let keyframe = objects(&Update::Keyframe(self.signed(Keyframe {
            session: self.session.clone(),
            tick: self.tick,
            root: self.root,
            state: self.state.clone().into_iter().collect(),
        })));
        if !self.track.fits(&keyframe) {
            return Err(PAST_A_GROUP);
        }
        self.track.say(alias, keyframe, &mut said);
        Ok(said)
    }

    pub(super) fn ran(
        &mut self,
        tick: u64,
        inputs: Vec<Input>,
        writes: Vec<Write>,
        root: Root,
    ) -> Result<Vec<Inbound>, TooLarge> {
        let mut said = Vec::new();
        if let Some(alias) = self.track.alias {
            let preconf = objects(&Update::Preconf(self.signed(Preconf {
                session: self.session.clone(),
                tick,
                root,
                inputs: inputs.clone(),
                writes: writes.clone(),
            })));
            if !self.track.fits(&preconf) {
                said = self.keyframe()?;
            }
            if !self.track.fits(&preconf) {
                return Err(PAST_A_GROUP);
            }
            self.track.say(alias, preconf, &mut said);
        }
        self.took(tick, &inputs, &writes, root);
        self.tick = tick;
        self.ran.push((Tick { tick, inputs, root }, writes));
        Ok(said)
    }

    pub(super) fn took(&mut self, tick: u64, inputs: &[Input], writes: &[Write], root: Root) {
        applied(&mut self.state, writes);
        for input in inputs {
            take_turn(&mut self.floors, tick, input);
        }
        self.root = root;
    }

    pub(super) fn again(&self, code: BlobId, from: u64, to: u64, ticks: Vec<Tick>) -> Log {
        Log {
            ticks,
            ..self.started(code, from, to)
        }
    }

    pub(super) fn committed_again(&mut self, next: u64) {
        self.base = self.state.clone();
        self.base_present = self.floors.keys().copied().collect();
        self.tick = next;
    }

    fn started(&self, code: BlobId, from: u64, to: u64) -> Log {
        Log {
            session: self.session.clone(),
            code,
            from,
            to,
            snapshot: self.base.clone().into_iter().collect(),
            present: self.base_present.iter().copied().collect(),
            ticks: Vec::new(),
        }
    }

    pub(super) fn log(
        &mut self,
        code: BlobId,
        from: u64,
        to: u64,
        fits: impl Fn(usize) -> bool,
    ) -> Result<Option<Log>, TooLarge> {
        self.behind = false;
        let due = self
            .ran
            .iter()
            .take_while(|(tick, _)| tick.tick <= to)
            .count();
        if due == 0 || to < from {
            return Ok(None);
        }
        let mut log = self.started(code, from, to);
        let mut bytes = abi::encode(&log).len();
        for (tick, _) in &self.ran[..due] {
            bytes += abi::encode(tick).len();
            if !fits(bytes) {
                break;
            }
            log.ticks.push(tick.clone());
        }
        let last = log.ticks.last().ok_or(PAST_A_BLOCK)?.tick;
        self.behind = log.ticks.len() < due;
        if self.behind {
            log.to = last;
        }
        Ok(Some(log))
    }

    pub(super) fn committed(&mut self, tip: &Tip) {
        let committed = self
            .ran
            .iter()
            .take_while(|(tick, _)| tick.tick < tip.next)
            .count();
        for (_, writes) in self.ran.drain(..committed) {
            applied(&mut self.base, &writes);
        }
        self.base_present = tip.present.iter().copied().collect();
    }
}
