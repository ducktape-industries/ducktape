//! A room's session off chain: its program's code on the kernel's runtime over a state of the
//! session's own, one call per input, and the root that state has after each tick.

#[cfg(test)]
mod tests;
pub mod wire;

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Bound;

use abi::session::{Call, Input, Log, STATE_BYTES, Tick, Write, entry_bytes};
use abi::version::Version;
use abi::{
    Cause, CryptoOp, Entry, Env, HostOp, HostReply, Invocation, Origin, Principal, ProgramCall,
    ProgramId, Refusal, Roles, Root, Scan, reason,
};
use borsh::{BorshDeserialize, BorshSerialize};
use runtime::{Code, Host, Limits, Runtime, price};
use sha2::{Digest as _, Sha256};

pub type State = BTreeMap<Vec<u8>, Vec<u8>>;

type Writes = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

/// How a session answers its program's crypto asks: the kernel's own, passed in by its owner.
pub type Crypto = fn(CryptoOp) -> HostReply;

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn state_root(state: &State) -> Root {
    abi::session::state_root(state.iter(), &mut sha256)
}

const INPUT_FUEL: u64 = 200_000_000;
const INPUT_MEMORY: u64 = 256 << 20;

pub fn bounded() -> Runtime {
    Runtime::bounded(INPUT_FUEL, INPUT_MEMORY)
}

pub fn budgeted(runtime: &Runtime) -> Runtime {
    runtime.rebounded(INPUT_FUEL, INPUT_MEMORY)
}

pub fn runtime(version: u64, founded: Limits) -> Runtime {
    match version >= Version::Limits as u64 {
        true => bounded(),
        false => Runtime::counted(founded),
    }
}

/// What a session's program runs under.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Setting {
    pub network: Vec<u8>,
    pub program: ProgramId,
    pub version: u64,
}

pub struct Engine {
    runtime: Runtime,
    code: Code,
    setting: Setting,
    crypto: Crypto,
    state: State,
    state_bytes: usize,
}

/// What one tick did: the keys it changed, the root after it and the fuel its calls burned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stepped {
    pub writes: Vec<Write>,
    pub root: Root,
    pub spent: u64,
}

impl Engine {
    pub fn new(
        runtime: Runtime,
        code: Code,
        setting: Setting,
        crypto: Crypto,
        state: State,
    ) -> Engine {
        let state_bytes = state
            .iter()
            .map(|(key, value)| entry_bytes(key, value))
            .sum();
        Engine {
            runtime,
            code,
            setting,
            crypto,
            state,
            state_bytes,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn root(&self) -> Root {
        state_root(&self.state)
    }

    pub async fn step(&mut self, tick: u64, inputs: &[Input]) -> Stepped {
        self.metered(tick, inputs, None).await.0
    }

    /// `step` on at most `left` fuel in all: each input runs on its own budget, or on what is left
    /// when that is less; `None` once an input ran out of a budget cut short, since the tick as its
    /// leader ran it could not be run within `left`.
    pub async fn step_within(&mut self, tick: u64, inputs: &[Input], left: u64) -> Option<Stepped> {
        let (stepped, cut) = self.metered(tick, inputs, Some(left)).await;
        (!cut).then_some(stepped)
    }

    async fn metered(
        &mut self,
        tick: u64,
        inputs: &[Input],
        mut left: Option<u64>,
    ) -> (Stepped, bool) {
        let bounded = self.setting.version >= Version::RoomBounds as u64;
        let mut own = self.runtime.limits().fuel;
        let mut changed: BTreeMap<Vec<u8>, Option<Vec<u8>>> = BTreeMap::new();
        let mut spent = 0u64;
        let mut cut = false;
        for input in inputs {
            let tick_is_spent = own == Some(0);
            if tick_is_spent {
                break;
            }
            let budget = match (own, left) {
                (Some(own), Some(left)) => Some(own.min(left)),
                (own, None) => own,
                (None, left) => left,
            };
            let (burned, applied, exhausted) = self.call(tick, input, budget).await;
            spent = spent.saturating_add(burned);
            left = left.map(|left| left.saturating_sub(burned));
            let cut_short = exhausted && budget != own;
            if cut_short {
                cut = true;
                break;
            }
            if bounded {
                own = own.map(|own| own.saturating_sub(burned));
            }
            let Some(writes) = applied else {
                continue;
            };
            let state_bytes = self.bytes_after(&writes);
            let outgrown = bounded && state_bytes > self.state_bytes.max(STATE_BYTES);
            if outgrown {
                continue;
            }
            self.state_bytes = state_bytes;
            for (key, value) in writes {
                match &value {
                    Some(value) => self.state.insert(key.clone(), value.clone()),
                    None => self.state.remove(&key),
                };
                changed.insert(key, value);
            }
        }
        let stepped = Stepped {
            writes: changed.into_iter().collect(),
            root: self.root(),
            spent,
        };
        (stepped, cut)
    }

    fn bytes_after(&self, writes: &Writes) -> usize {
        writes
            .iter()
            .fold(self.state_bytes, |bytes, (key, written)| {
                let of = |value: &Vec<u8>| entry_bytes(key, value);
                let without = bytes - self.state.get(key).map_or(0, of);
                without + written.as_ref().map_or(0, of)
            })
    }

    async fn call(
        &self,
        tick: u64,
        input: &Input,
        budget: Option<u64>,
    ) -> (u64, Option<Writes>, bool) {
        let mut overlay = Overlay {
            base: &self.state,
            writes: BTreeMap::new(),
            crypto: self.crypto,
            runtime: &self.runtime,
            version: self.setting.version,
        };
        let invocation = Invocation {
            env: self.env(tick, input),
            call: ProgramCall::Session(Call {
                tick,
                input: input.clone(),
            }),
        };
        let mut fuel = budget;
        let ran = self
            .runtime
            .run(&self.code, invocation, &mut overlay, &mut fuel)
            .await;
        let burned = budget.zip(fuel).map_or(0, |(budget, left)| budget - left);
        let applied = matches!(ran, Ok(Ok(())));
        (burned, applied.then_some(overlay.writes), fuel == Some(0))
    }

    fn env(&self, tick: u64, input: &Input) -> Env {
        Env {
            network: self.setting.network.clone(),
            height: tick,
            time: 0,
            me: self.setting.program.clone(),
            origin: Origin::System,
            sender: Some(Principal::Account(input.account)),
            roles: Roles::default(),
            cause: Cause::Direct,
        }
    }
}

/// Where a replay of a log first parts from what the log says.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Replayed {
    /// Every tick's root is the one the log names.
    Matched { end: Root },
    /// The snapshot the log starts from does not have the root the range starts from.
    Snapshot { expected: Root, found: Root },
    /// The tick at `position` in the log ran from `state` to `found`, not the `expected` root
    /// the log names.
    Diverged {
        position: u64,
        tick: u64,
        expected: Root,
        found: Root,
        state: State,
    },
}

/// Runs `log` again from its snapshot, which must have `prev_root`.
pub async fn replay(mut engine: Engine, prev_root: Root, log: &Log) -> Replayed {
    let found = engine.root();
    if found != prev_root {
        return Replayed::Snapshot {
            expected: prev_root,
            found,
        };
    }
    let mut state = engine.state().clone();
    for (position, Tick { tick, inputs, root }) in log.ticks.iter().enumerate() {
        let stepped = engine.step(*tick, inputs).await;
        if stepped.root != *root {
            return Replayed::Diverged {
                position: position as u64,
                tick: *tick,
                expected: *root,
                found: stepped.root,
                state,
            };
        }
        for (key, value) in stepped.writes {
            match value {
                Some(value) => state.insert(key, value),
                None => state.remove(&key),
            };
        }
    }
    Replayed::Matched { end: engine.root() }
}

struct Overlay<'s> {
    base: &'s State,
    writes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    crypto: Crypto,
    runtime: &'s Runtime,
    version: u64,
}

impl Overlay<'_> {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        match self.writes.get(key) {
            Some(written) => written.clone(),
            None => self.base.get(key).cloned(),
        }
    }

    fn scan(&self, scan: &Scan, fuel: &mut Option<u64>) -> HostReply {
        let mut base = ranged(self.base, scan).peekable();
        let mut writes = ranged(&self.writes, scan).peekable();
        let merged = std::iter::from_fn(|| {
            let order = match (base.peek(), writes.peek()) {
                (None, None) => return None,
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some((kept, _)), Some((written, _))) => match scan.reverse {
                    false => kept.cmp(written),
                    true => written.cmp(kept),
                },
            };
            match order {
                Ordering::Less => base.next().map(|(key, value)| (key, Some(value))),
                Ordering::Equal => {
                    base.next();
                    writes.next().map(|(key, value)| (key, value.as_ref()))
                }
                Ordering::Greater => writes.next().map(|(key, value)| (key, value.as_ref())),
            }
        });
        self.passed(merged, scan, fuel)
    }

    fn committed_scan(&self, scan: &Scan, fuel: &mut Option<u64>) -> HostReply {
        let rows = ranged(self.base, scan).map(|(key, value)| (key, Some(value)));
        self.passed(rows, scan, fuel)
    }

    fn passed<'r>(
        &self,
        rows: impl Iterator<Item = (&'r Vec<u8>, Option<&'r Vec<u8>>)>,
        scan: &Scan,
        fuel: &mut Option<u64>,
    ) -> HostReply {
        let limit = scan.limit.map_or(usize::MAX, |limit| limit as usize);
        let mut entries = Vec::new();
        for (key, value) in rows {
            if entries.len() == limit {
                break;
            }
            let price = price::scanned(key, value.map(Vec::as_slice).unwrap_or_default());
            if !self.runtime.charge(fuel, price) {
                return HostReply::Refused(Refusal::new(reason::CAPACITY, runtime::OUT_OF_FUEL));
            }
            entries.extend(value.map(|value| Entry {
                key: key.clone(),
                value: value.clone(),
            }));
        }
        HostReply::Entries(entries)
    }
}

type Rows<'r, V> = Box<dyn Iterator<Item = (&'r Vec<u8>, &'r V)> + 'r>;

fn ranged<'r, V>(rows: &'r BTreeMap<Vec<u8>, V>, scan: &Scan) -> Rows<'r, V> {
    let lo = scan.lo.as_slice();
    let hi = match &scan.hi {
        Some(hi) => Bound::Excluded(hi.as_slice().max(lo)),
        None => Bound::Unbounded,
    };
    let range = rows.range::<[u8], _>((Bound::Included(lo), hi));
    match scan.reverse {
        false => Box::new(range),
        true => Box::new(range.rev()),
    }
}

const OUTSIDE_THE_SESSION: &str = "a session serves its program its own state and crypto alone";

#[async_trait::async_trait]
impl Host for Overlay<'_> {
    fn version(&self) -> u64 {
        self.version
    }

    async fn call(&mut self, op: HostOp, fuel: &mut Option<u64>) -> HostReply {
        match op {
            HostOp::Get(key) => HostReply::Value(self.get(&key)),
            HostOp::Set { key, value } => {
                self.writes.insert(key, Some(value));
                HostReply::Done
            }
            HostOp::Delete(key) => {
                self.writes.insert(key, None);
                HostReply::Done
            }
            HostOp::Scan(scan) => self.scan(&scan, fuel),
            HostOp::CommittedGet(key) => HostReply::Value(self.base.get(&key).cloned()),
            HostOp::CommittedScan(scan) => self.committed_scan(&scan, fuel),
            HostOp::Crypto(op) => (self.crypto)(op),
            HostOp::Event(_) | HostOp::Output(_) | HostOp::Respond(_) => HostReply::Done,
            HostOp::BlobPutAlone { .. }
            | HostOp::BlobGet(_)
            | HostOp::BlobStat(_)
            | HostOp::BlobRead { .. }
            | HostOp::Root(_)
            | HostOp::Query { .. }
            | HostOp::Emit(_)
            | HostOp::Await { .. }
            | HostOp::Defer
            | HostOp::Resume { .. }
            | HostOp::Resource { .. }
            | HostOp::SetOwned { .. }
            | HostOp::BlobRelease(_)
            | HostOp::BlobPut { .. }
            | HostOp::BlobReleaseLines { .. }
            | HostOp::Client
            | HostOp::BlobHold { .. }
            | HostOp::Replay(_)
            | HostOp::Carry { .. }
            | HostOp::BlobUnread { .. }
            | HostOp::BlobStowed(_)
            | HostOp::BlobStow { .. }
            | HostOp::BlobStowage
            | HostOp::BlobReaders => {
                HostReply::Refused(Refusal::new(reason::UNSUPPORTED, OUTSIDE_THE_SESSION))
            }
        }
    }
}
