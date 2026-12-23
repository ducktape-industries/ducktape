use std::collections::BTreeMap;

use crate::{
    AccountNumber, BlobId, BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, Root, Scheme,
    view_sign,
};

#[cfg(test)]
mod tests;

/// The track a session publishes its signed [`Update`]s on: a [`Keyframe`] opening each group,
/// then one [`Preconf`] for every tick that took inputs, either in pieces ([`Update::Part`])
/// where it is longer than a relay object.
pub const STATE_TRACK: &str = "session/state";
/// The track a player publishes its signed [`Input`]s on, as `session/input/<account>`.
pub const INPUT_TRACKS: &str = "session/input";
/// The namespace a node signs a [`Preconf`] in.
pub const PRECONF_NAMESPACE: &[u8] = b"ducktape/session/preconf";
/// The purpose a player's view signs an input's [`Signing`] under (`key.sign`).
pub const INPUT_PURPOSE: &str = "session-input";

pub fn input_track(account: AccountNumber) -> String {
    format!("{INPUT_TRACKS}/{account}")
}

/// What a player's key signs for one input, under [`view_sign::VIEW_SIGN`]: the statement of
/// [`INPUT_PURPOSE`] over the borsh [`Signing`] by the session program's view, which a view's
/// `key.sign` names by its own program.
pub fn input_statement(session: &Session, seq: u64, body: &[u8]) -> Vec<u8> {
    let signing = Signing {
        session: session.clone(),
        seq,
        body: body.to_vec(),
    };
    view_sign::statement(&session.program, INPUT_PURPOSE, &crate::encode(&signing))
}

/// One room's session: the room's program and the room.
#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, BorshSerialize, BorshDeserialize, BorshSchema,
)]
pub struct Session {
    pub program: ProgramId,
    pub room: String,
}

/// What a room's program declares for a room's session: how long one tick is, and how
/// many finalized blocks one commit spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Declared {
    pub tick_micros: u64,
    pub commit_every: u64,
}

/// What a player signs for one input: the session, its number and the body. The number is a tick,
/// one more than the last the player heard or than its last input's number, whichever is later: it
/// belongs to this stay in the room and to no earlier one ([`in_turn`]).
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Signing {
    pub session: Session,
    pub seq: u64,
    pub body: Vec<u8>,
}

/// One input as a player's host sent it on its input track: its [`Signing`]'s seq and body,
/// the key that signed [`input_statement`] and in which scheme, and the proof. Whether the key is
/// the account's is the sessions role's to check, at the block that takes the commit holding it.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Sent {
    pub seq: u64,
    pub body: Vec<u8>,
    pub scheme: Scheme,
    pub key: Vec<u8>,
    pub proof: Vec<u8>,
}

/// What happened for one player at a tick.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Event {
    /// Its input track came up: it is in the room.
    Joined,
    /// It sent an input.
    Sent(Sent),
    /// Its input track went down: it left, or its connection did.
    Left,
}

/// One input in a session's log: whose it is and what happened.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Input {
    pub account: AccountNumber,
    pub event: Event,
}

/// The least number the next input of each player in the room may carry: the tick it joined at,
/// then one more than its last input's. A player who left is not in it.
pub type Floors = BTreeMap<AccountNumber, u64>;

/// Whether `account`'s input numbered `seq` may run at `tick`: it is in the room, and the number
/// is no lower than its floor and no later than the tick itself, so none runs twice and none of an
/// earlier stay runs again.
pub fn in_turn(floors: &Floors, tick: u64, account: AccountNumber, seq: u64) -> bool {
    floors
        .get(&account)
        .is_some_and(|floor| (*floor..=tick).contains(&seq))
}

/// Moves `floors` past an input that runs at `tick`.
pub fn take_turn(floors: &mut Floors, tick: u64, input: &Input) {
    match &input.event {
        Event::Joined => {
            floors.insert(input.account, tick);
        }
        Event::Sent(sent) => {
            if let Some(floor) = floors.get_mut(&input.account) {
                *floor = sent.seq.saturating_add(1);
            }
        }
        Event::Left => {
            floors.remove(&input.account);
        }
    }
}

/// What a session asks its program for one input at one tick.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Call {
    pub tick: u64,
    pub input: Input,
}

/// One tick that took inputs, in the order the session ran them, and its state's root after.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Tick {
    pub tick: u64,
    pub inputs: Vec<Input>,
    pub root: Root,
}

/// What a commit's log blob holds: the state the range starts from, and every tick in it
/// that took inputs.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Log {
    pub session: Session,
    pub code: BlobId,
    pub from: u64,
    pub to: u64,
    pub snapshot: Vec<(Vec<u8>, Vec<u8>)>,
    pub present: Vec<AccountNumber>,
    pub ticks: Vec<Tick>,
}

/// One period of a session as its node commits it: ticks `from..=to` ran `code` from
/// `prev_root` to `end_root`; `inputs_root` and `roots_root` are the merkle roots of
/// [`inputs_leaf`] and [`root_leaf`] over the log's ticks, in order.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Commit {
    pub session: Session,
    pub code: BlobId,
    pub from: u64,
    pub to: u64,
    pub prev_root: Root,
    pub inputs_root: Root,
    pub roots_root: Root,
    pub end_root: Root,
    pub log: BlobId,
}

/// An input a preconf took: its sender, seq and the sha256 of its borsh [`Input`].
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Included {
    pub account: AccountNumber,
    pub seq: u64,
    pub input: [u8; 32],
}

/// One key a tick changed: its new value, or `None` where the tick deleted it.
pub type Write = (Vec<u8>, Option<Vec<u8>>);

/// What a session's node tells its clients after a tick that took inputs: its root, the
/// inputs it took (each player's receipt for its own) and the keys it changed.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Preconf {
    pub session: Session,
    pub tick: u64,
    pub root: Root,
    pub inputs: Vec<Input>,
    pub writes: Vec<Write>,
}

/// A session's whole state at a tick, as the first object of each group on its state track.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Keyframe {
    pub session: Session,
    pub tick: u64,
    pub root: Root,
    pub state: Vec<(Vec<u8>, Vec<u8>)>,
}

/// One object of a session's state track.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Update {
    /// The state a group starts from.
    Keyframe(Signed<Keyframe>),
    /// One tick after it.
    Preconf(Signed<Preconf>),
    /// A piece of one of the others, whose borsh is the bytes joined in a row up to the `last`.
    Part { last: bool, bytes: Vec<u8> },
}

/// A value and the ed25519 node key that signed its borsh bytes in [`PRECONF_NAMESPACE`].
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Signed<T> {
    pub body: T,
    pub key: Vec<u8>,
    pub signature: Vec<u8>,
}

/// The kernel's replay of one tick (`HostOp::Replay`): `program`'s `code` over `state`, which
/// must have `prev_root`, taking `inputs` at `tick`. Answers the root after it.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Replay {
    pub program: ProgramId,
    pub code: BlobId,
    pub state: Vec<(Vec<u8>, Vec<u8>)>,
    pub prev_root: Root,
    pub tick: u64,
    pub inputs: Vec<Input>,
}

/// Where a session's standing commits end: the tick the next commit starts at, the root it
/// starts from and who is present there.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Tip {
    pub next: u64,
    pub root: Root,
    pub present: Vec<AccountNumber>,
}

/// What the sessions role keeps for one session: its declaration, the node key leading it, the
/// height it was last claimed, committed, failed or, with a failure standing, declared again at,
/// how many commits it holds, where the standing ones end, the voided commits still to be
/// committed again, in order, and whether its program ended it.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Row {
    pub declared: Declared,
    pub leader: Option<Vec<u8>>,
    pub since: u64,
    pub commits: u64,
    pub tip: Tip,
    pub redo: Vec<u64>,
    pub ended: bool,
}

/// Why node `by` could not lead a session running `code`, `reason` a word like [`unled`]'s.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Failure {
    pub code: BlobId,
    pub by: Vec<u8>,
    pub height: u64,
    pub reason: String,
    pub detail: String,
}

/// The words of a [`Failure`]'s reason.
pub mod unled {
    pub const CODE_MISSING: &str = "code_missing";
    pub const CODE_REFUSED: &str = "code_refused";
    pub const COMMIT_REFUSED: &str = "commit_refused";
    pub const HISTORY_MISSING: &str = "history_missing";
    pub const NO_ACCOUNT: &str = "no_account";
    pub const NOT_GRANTED: &str = "not_granted";
    pub const NOT_STARTED: &str = "not_started";
    pub const TOO_LARGE: &str = "too_large";
}

/// One commit as the sessions role holds it: what it says, the node key that sent it, the
/// height it landed at and what settlement made of it.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Committed {
    pub commit: Commit,
    pub by: Vec<u8>,
    pub height: u64,
    pub standing: Standing,
}

/// What settlement made of a commit.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Standing {
    /// No settlement touched it.
    Standing,
    /// The kernel ran its tick at `position` to `replayed`, not the root its node signed.
    Forged { position: u64, replayed: Root },
    /// The settlement of commit `by`, before it, voided it.
    Voided { by: u64 },
    /// The input at `input` of its tick at `position` carries a proof its key did not make, so
    /// its node is believed for none; the range is committed again with only who came and left.
    Unsigned { position: u64, input: u64 },
}

/// The ticks a voided commit is committed again with, each by its number with its inputs: its
/// log's own, or, of one found [`Standing::Unsigned`], only who joined and left, less a tick that
/// leaves with none.
pub fn again(log: &Log, standing: &Standing) -> Vec<(u64, Vec<Input>)> {
    let ticks = log.ticks.iter();
    match standing {
        Standing::Standing | Standing::Forged { .. } | Standing::Voided { .. } => ticks
            .map(|tick| (tick.tick, tick.inputs.clone()))
            .collect(),
        Standing::Unsigned { .. } => ticks
            .map(|tick| (tick.tick, came_and_left(&tick.inputs)))
            .filter(|(_, inputs)| !inputs.is_empty())
            .collect(),
    }
}

fn came_and_left(inputs: &[Input]) -> Vec<Input> {
    inputs
        .iter()
        .filter(|input| matches!(input.event, Event::Joined | Event::Left))
        .cloned()
        .collect()
}

/// The hash every session tree is built with; its owner passes sha256.
pub type Hash<'h> = &'h mut dyn FnMut(&[u8]) -> [u8; 32];

const LEAF: u8 = 0;
const NODE: u8 = 1;
const EMPTY: u8 = 2;

pub fn state_leaf(key: &[u8], value: &[u8], hash: Hash<'_>) -> [u8; 32] {
    let mut bytes = Vec::with_capacity(5 + key.len() + value.len());
    bytes.push(LEAF);
    bytes.extend_from_slice(&(key.len() as u32).to_le_bytes());
    bytes.extend_from_slice(key);
    bytes.extend_from_slice(value);
    hash(&bytes)
}

pub fn root_leaf(tick: u64, root: &Root, hash: Hash<'_>) -> [u8; 32] {
    let mut bytes = Vec::with_capacity(41);
    bytes.push(LEAF);
    bytes.extend_from_slice(&tick.to_le_bytes());
    bytes.extend_from_slice(&root.0);
    hash(&bytes)
}

pub fn inputs_leaf(tick: u64, inputs: &[Input], hash: Hash<'_>) -> [u8; 32] {
    let mut bytes = vec![LEAF];
    bytes.extend_from_slice(&tick.to_le_bytes());
    bytes.extend_from_slice(&crate::encode(&inputs.to_vec()));
    hash(&bytes)
}

/// The root of a session's state: the merkle root of its entries' [`state_leaf`]s in key order.
pub fn state_root<'e>(
    entries: impl IntoIterator<Item = (&'e Vec<u8>, &'e Vec<u8>)>,
    hash: Hash<'_>,
) -> Root {
    let leaves: Vec<[u8; 32]> = entries
        .into_iter()
        .map(|(key, value)| state_leaf(key, value, hash))
        .collect();
    Root(merkle::root(&leaves, hash))
}

pub mod merkle {
    use super::{EMPTY, Hash, NODE};
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

    /// Where a leaf sits among `count` leaves, and the siblings from it up to the root.
    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Proof {
        pub index: u64,
        pub count: u64,
        pub siblings: Vec<[u8; 32]>,
    }

    fn node(left: &[u8; 32], right: &[u8; 32], hash: Hash<'_>) -> [u8; 32] {
        let mut bytes = [0u8; 65];
        bytes[0] = NODE;
        bytes[1..33].copy_from_slice(left);
        bytes[33..].copy_from_slice(right);
        hash(&bytes)
    }

    fn level_up(level: &[[u8; 32]], hash: Hash<'_>) -> Vec<[u8; 32]> {
        level
            .chunks(2)
            .map(|pair| match pair {
                [left, right] => node(left, right, hash),
                [alone] => *alone,
                _ => unreachable!("chunks of two"),
            })
            .collect()
    }

    /// The root of `leaves`: pairs hash up level by level, and a level's odd last node
    /// rises as it is.
    pub fn root(leaves: &[[u8; 32]], hash: Hash<'_>) -> [u8; 32] {
        if leaves.is_empty() {
            return hash(&[EMPTY]);
        }
        let mut level = leaves.to_vec();
        while level.len() > 1 {
            level = level_up(&level, hash);
        }
        level[0]
    }

    pub fn prove(leaves: &[[u8; 32]], index: usize, hash: Hash<'_>) -> Option<Proof> {
        if index >= leaves.len() {
            return None;
        }
        let mut siblings = Vec::new();
        let mut level = leaves.to_vec();
        let mut at = index;
        while level.len() > 1 {
            let sibling = at ^ 1;
            if let Some(node) = level.get(sibling) {
                siblings.push(*node);
            }
            level = level_up(&level, hash);
            at /= 2;
        }
        Some(Proof {
            index: index as u64,
            count: leaves.len() as u64,
            siblings,
        })
    }

    pub fn verify(root: &[u8; 32], leaf: &[u8; 32], proof: &Proof, hash: Hash<'_>) -> bool {
        if proof.index >= proof.count {
            return false;
        }
        let mut siblings = proof.siblings.iter();
        let mut at = proof.index;
        let mut width = proof.count;
        let mut node_hash = *leaf;
        while width > 1 {
            let rises_alone = at == width - 1 && width % 2 == 1;
            if !rises_alone {
                let Some(sibling) = siblings.next() else {
                    return false;
                };
                node_hash = match at % 2 {
                    0 => node(&node_hash, sibling, hash),
                    _ => node(sibling, &node_hash, hash),
                };
            }
            at /= 2;
            width = width.div_ceil(2);
        }
        let spent_every_sibling = siblings.next().is_none();
        spent_every_sibling && node_hash == *root
    }
}
