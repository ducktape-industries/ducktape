//! What the node records at each epoch close and each height a later block stamps, with the heading of
//! that block, the view of each close until a later height is stamped, and the proofs it builds from
//! them. `run.rs` writes a close as it applies its block and opens it as the block that stamps it is
//! final.
use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use abi::prove::{CertificateKind, Header, StateProof};
use abi::{ProgramId, ProgramRoot, Root};
use arc_swap::ArcSwap;
use borsh::{BorshDeserialize, BorshSerialize};
use chain_frame::finalized::Certificate;
use commonware_codec::Encode as _;
use consensus::Network;
use node::{Block, Node};
use state::{Log, OpProof, RowAt};
use tokio::sync::watch;

use crate::history::History;
use crate::{Context, Error, Result};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Closed {
    pub epoch: u64,
    pub height: u64,
    pub roots: Vec<(ProgramId, Root)>,
    pub sizes: BTreeMap<ProgramId, u64>,
    pub validators: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Opened {
    pub height: u64,
    pub block: Vec<u8>,
    pub certificate: Vec<u8>,
}

impl stored::Stored for Closed {
    const RECORD: &'static str = "a kept epoch-close record";
}

impl stored::Stored for Opened {
    const RECORD: &'static str = "a kept epoch-opening record";
}

impl Closed {
    pub(crate) fn programs(&self) -> std::result::Result<Vec<ProgramRoot>, Unbuilt> {
        self.roots
            .iter()
            .map(|(program, root)| {
                let size = *self
                    .sizes
                    .get(program)
                    .ok_or_else(|| Unbuilt::Unsized(self.height, program.clone()))?;
                Ok(ProgramRoot {
                    program: program.clone(),
                    root: *root,
                    size,
                })
            })
            .collect()
    }
}

pub struct Close<V> {
    pub closed: Arc<Closed>,
    pub opened: Arc<Opened>,
    pub view: V,
}

pub(crate) type OpenedClose = (Arc<Closed>, Arc<Opened>);

pub struct Closes<V> {
    recent: std::sync::Mutex<BTreeMap<u64, Closed>>,
    viewed: std::sync::Mutex<BTreeMap<u64, V>>,
    newest: watch::Sender<Option<Arc<Close<V>>>>,
    closed: ArcSwap<BTreeMap<u64, Arc<Closed>>>,
    opened: ArcSwap<BTreeMap<u64, Arc<Opened>>>,
    kept: History,
    proven_closes: std::num::NonZeroUsize,
}

impl<V> Closes<V> {
    pub(crate) fn load(kept: History, proven_closes: std::num::NonZeroUsize) -> Result<Closes<V>> {
        let mut closed = BTreeMap::new();
        for record in kept.closes()? {
            let record: Closed = stored::decode(&record)?;
            closed.insert(record.height, Arc::new(record));
        }
        let mut opened = BTreeMap::new();
        for record in kept.openings()? {
            let record: Opened = stored::decode(&record)?;
            opened.insert(record.height, Arc::new(record));
        }
        Ok(Closes {
            recent: std::sync::Mutex::default(),
            viewed: std::sync::Mutex::default(),
            newest: watch::Sender::new(None),
            closed: ArcSwap::from_pointee(closed),
            opened: ArcSwap::from_pointee(opened),
            kept,
            proven_closes,
        })
    }

    pub(crate) fn snapshot<E: Context>(
        node: &Node<E>,
        network: &Network,
        height: u64,
    ) -> Result<Closed> {
        let epoch = network.epoch_after(height);
        let store = node.host().store();
        let programs = store.roots().map_err(host::Error::from)?;
        let roots = programs
            .iter()
            .map(|program| (program.program.clone(), program.root))
            .collect();
        let sizes = programs
            .iter()
            .map(|program| (program.program.clone(), program.size))
            .collect();
        let validators = node
            .epoch_validators(epoch)?
            .ok_or_else(|| Error::Corrupt(format!("the close of epoch {epoch} seats no one")))?;
        Ok(Closed {
            epoch,
            height,
            roots,
            sizes,
            validators,
        })
    }

    pub(crate) fn close<E: Context>(
        &self,
        node: &Node<E>,
        network: &Network,
        height: u64,
        view: Option<V>,
    ) -> Result<()> {
        let closed = Self::snapshot(node, network, height)?;
        if network.closes_an_epoch(height) {
            for (_, commitment) in node.host().store().commitments() {
                commitment
                    .hold(self.proven_closes)
                    .map_err(host::Error::from)?;
            }
            self.recalled().clear();
            self.views().clear();
        }
        self.keep(closed)?;
        self.view_at(height, view);
        Ok(())
    }

    fn recalled(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, Closed>> {
        self.recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn views(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, V>> {
        self.viewed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn view_at(&self, height: u64, view: Option<V>) {
        if let Some(view) = view {
            self.views().insert(height, view);
        }
    }

    pub(crate) fn remember<E: Context>(
        &self,
        node: &Node<E>,
        network: &Network,
        height: u64,
        view: Option<V>,
    ) -> Result<()> {
        let closed = Self::snapshot(node, network, height)?;
        self.hold_back(closed);
        self.view_at(height, view);
        Ok(())
    }

    fn hold_back(&self, closed: Closed) {
        self.recalled().insert(closed.height, closed);
    }

    fn recall(&self, height: u64) -> Option<Closed> {
        let mut recent = self.recalled();
        let recalled = recent.remove(&height)?;
        *recent = recent.split_off(&height);
        Some(recalled)
    }

    pub(crate) fn hold_reopened<E: Context>(&self, node: &Node<E>) {
        if self.closed.load().is_empty() {
            return;
        }
        for (_, commitment) in node.host().store().commitments() {
            commitment.keep_until_held();
        }
    }

    pub(crate) fn keep(&self, closed: Closed) -> Result<()> {
        self.kept
            .keep_close(closed.height, stored::encode(&closed))?;
        let between = between(&self.closed.load(), &closed);
        let closed = Arc::new(closed);
        self.closed.rcu(|closes| {
            let mut closes = BTreeMap::clone(closes);
            closes.insert(closed.height, closed.clone());
            for height in &between {
                closes.remove(height);
            }
            closes
        });
        self.opened.rcu(|openings| {
            let mut openings = BTreeMap::clone(openings);
            for height in &between {
                openings.remove(height);
            }
            openings
        });
        self.kept.forget_closes(&between)
    }

    pub(crate) fn opened_by(
        &self,
        block: &Block,
        certificate: &Certificate,
    ) -> Result<Option<OpenedClose>> {
        let Some((_, settled)) = block.records().last() else {
            return Ok(None);
        };
        let height = settled.height;
        let opened = self.open(Opened {
            height,
            block: block.heading().to_vec(),
            certificate: certificate.encode().to_vec(),
        })?;
        if !opened {
            return Ok(None);
        }
        self.forget_before(height)?;
        Ok(self.at(height).zip(self.opening(height)))
    }

    fn open(&self, opened: Opened) -> Result<bool> {
        let recalled = self.recall(opened.height);
        let closed = recalled.is_some() || self.at(opened.height).is_some();
        if !closed {
            return Ok(false);
        }
        self.kept
            .keep_opening(opened.height, stored::encode(&opened))?;
        let opened = Arc::new(opened);
        self.opened.rcu(|openings| {
            let mut openings = BTreeMap::clone(openings);
            openings.insert(opened.height, opened.clone());
            openings
        });
        if let Some(recalled) = recalled {
            self.keep(recalled)?;
        }
        self.stamped(opened);
        Ok(true)
    }

    fn stamped(&self, opened: Arc<Opened>) {
        let view = {
            let mut views = self.views();
            let view = views.remove(&opened.height);
            *views = views.split_off(&opened.height);
            view
        };
        let (Some(view), Some(closed)) = (view, self.at(opened.height)) else {
            return;
        };
        let close = Close {
            closed,
            opened,
            view,
        };
        self.newest.send_replace(Some(Arc::new(close)));
    }

    pub(crate) fn newest(&self) -> Option<Arc<Close<V>>> {
        self.newest.borrow().clone()
    }

    /// The newest close once it is at `floor` or past it, and none as soon as the node holds none.
    /// A floor past the node's `tip` may never come, so it is waited for by nobody.
    pub(crate) async fn reaching(&self, floor: Option<u64>, tip: u64) -> Option<Arc<Close<V>>> {
        let floor = floor.filter(|floor| *floor <= tip).unwrap_or_default();
        let mut newest = self.newest.subscribe();
        let answers = |close: &Option<Arc<Close<V>>>| {
            close
                .as_ref()
                .is_none_or(|close| close.closed.height >= floor)
        };
        let reached = newest.wait_for(answers).await.ok()?;
        reached.clone()
    }

    pub(crate) fn withdraw(&self) {
        self.views().clear();
        self.newest.send_replace(None);
    }

    pub(crate) fn opening(&self, height: u64) -> Option<Arc<Opened>> {
        self.opened.load().get(&height).cloned()
    }

    pub(crate) fn newest_opened(&self) -> Option<(Arc<Closed>, Arc<Opened>)> {
        self.newest_first().into_iter().find_map(|closed| {
            let opened = self.opening(closed.height)?;
            Some((closed, opened))
        })
    }

    pub fn newest_first(&self) -> Vec<Arc<Closed>> {
        self.closed.load().values().rev().cloned().collect()
    }

    pub fn at(&self, height: u64) -> Option<Arc<Closed>> {
        self.closed.load().get(&height).cloned()
    }

    fn forget_before(&self, floor: u64) -> Result<()> {
        let closes = self.closed.load();
        let openings = self.opened.load();
        let mut forgotten: Vec<u64> = closes.range(..floor).map(|(height, _)| *height).collect();
        forgotten.extend(openings.range(..floor).map(|(height, _)| *height));
        if forgotten.is_empty() {
            return Ok(());
        }
        self.closed
            .rcu(|closes| BTreeMap::clone(closes).split_off(&floor));
        self.opened
            .rcu(|openings| BTreeMap::clone(openings).split_off(&floor));
        self.kept.forget_closes(&forgotten)
    }
}

fn between(closes: &BTreeMap<u64, Arc<Closed>>, newest: &Closed) -> Vec<u64> {
    let mut earlier = closes
        .values()
        .filter(|closed| closed.epoch == newest.epoch && closed.height < newest.height)
        .map(|closed| closed.height);
    earlier.next();
    earlier.collect()
}

#[derive(Debug, thiserror::Error)]
pub enum Unbuilt {
    #[error("the close at height {0} recorded no log size for {1}")]
    Unsized(u64, ProgramId),
    #[error("this node serves no commitment of {0}")]
    Unserved(ProgramId),
    #[error("the close at height {0} recorded no root for {1}")]
    Unrooted(u64, ProgramId),
    #[error("this node holds no close whose next block it recorded")]
    Unopened,
    #[error("the {program} log no longer proves {key} at size {size}")]
    Unproven {
        program: ProgramId,
        key: String,
        size: u64,
    },
    #[error(transparent)]
    State(#[from] state::Error),
}

#[derive(BorshDeserialize, BorshSerialize)]
pub(crate) struct Witness {
    roots: Vec<(u32, ProgramRoot)>,
    roots_proof: Vec<u8>,
    validators: Vec<Vec<u8>>,
    validators_proof: StateProof,
}

impl Witness {
    pub(crate) fn header(self, block: Vec<u8>, certificate: Vec<u8>) -> Header {
        Header {
            kind: CertificateKind::Ed25519SimplexFinalize,
            block,
            certificate,
            roots: self.roots,
            roots_proof: self.roots_proof,
            validators: self.validators,
            validators_proof: self.validators_proof,
        }
    }
}

pub async fn header_of<E: Context>(
    log: &impl Fn(&str) -> Option<Log<E>>,
    closed: &Closed,
    opened: &Opened,
    program: &str,
) -> std::result::Result<Header, Unbuilt> {
    let witness = witness(log, closed, program).await?;
    Ok(witness.header(opened.block.clone(), opened.certificate.clone()))
}

pub(crate) async fn witness<E: Context>(
    log: &impl Fn(&str) -> Option<Log<E>>,
    closed: &Closed,
    program: &str,
) -> std::result::Result<Witness, Unbuilt> {
    let (roots, roots_proof) = opened_for(closed, program)?;
    let validators_proof = seated(log, closed).await?;
    Ok(Witness {
        roots,
        roots_proof,
        validators: closed.validators.clone(),
        validators_proof,
    })
}

pub(crate) type Rooted = (Vec<(u32, ProgramRoot)>, Vec<u8>);

pub(crate) fn opened_for(closed: &Closed, program: &str) -> std::result::Result<Rooted, Unbuilt> {
    light::roots::open(&closed.programs()?, &[host::NETWORK, program])
        .ok_or_else(|| Unbuilt::Unrooted(closed.height, program.to_owned()))
}

pub(crate) async fn seated<E: Context>(
    log: &impl Fn(&str) -> Option<Log<E>>,
    closed: &Closed,
) -> std::result::Result<StateProof, Unbuilt> {
    let key = host::epoch_validators(closed.epoch);
    let value = abi::encode(&closed.validators);
    let OpProof { location, proof } = prove(log, closed, host::NETWORK, &key, &value).await?;
    Ok(StateProof { location, proof })
}

pub async fn rows<E: Context, V>(
    closes: &Closes<V>,
    log: &impl Fn(&str) -> Option<Log<E>>,
    place_of: &impl Fn(&str) -> Option<String>,
    asked: light::Prove,
) -> std::result::Result<light::Proved, Unbuilt> {
    let (closed, opened) = closes.newest_opened().ok_or(Unbuilt::Unopened)?;
    rows_at(&closed, &opened, log, place_of, asked).await
}

pub async fn rows_at<E: Context>(
    closed: &Closed,
    opened: &Opened,
    log: &impl Fn(&str) -> Option<Log<E>>,
    place_of: &impl Fn(&str) -> Option<String>,
    asked: light::Prove,
) -> std::result::Result<light::Proved, Unbuilt> {
    let light::Prove { program, rows } = asked;
    let (place, size) = logged_as(closed, place_of, &program)?;
    let header = header_of(log, closed, opened, &place).await?;
    let read = log(&place).ok_or_else(|| Unbuilt::Unserved(place.clone()))?;
    let pages = Some(NonZeroU64::MIN);
    let mut proven = Vec::with_capacity(rows.len());
    for light::Asked { key, value, before } in rows {
        let row = match &value {
            Some(prefix) => read.row_starting(size, &key, prefix, before, pages).await?,
            None => read.row_at(size, &key, None, before, pages).await?,
        };
        proven.push(light::Proven {
            key,
            found: found(row),
        });
    }
    Ok(light::Proved {
        header,
        rows: proven,
    })
}

fn logged_as(
    closed: &Closed,
    place_of: &impl Fn(&str) -> Option<String>,
    program: &str,
) -> std::result::Result<(ProgramId, u64), Unbuilt> {
    let place =
        place_of(program).ok_or_else(|| Unbuilt::Unrooted(closed.height, program.to_owned()))?;
    let size = *closed
        .sizes
        .get(&place)
        .ok_or_else(|| Unbuilt::Unsized(closed.height, place.clone()))?;
    Ok((place, size))
}

fn found(read: RowAt) -> light::Found {
    match read {
        RowAt::Written {
            value,
            proof: OpProof { location, proof },
        } => light::Found::Written {
            value,
            proof: StateProof { location, proof },
        },
        RowAt::Absent => light::Found::Absent,
        RowAt::Before(end) => light::Found::Before(end),
        RowAt::Unheld => light::Found::Unheld,
    }
}

pub(crate) async fn prove<E: Context>(
    log: &impl Fn(&str) -> Option<Log<E>>,
    closed: &Closed,
    program: &str,
    key: &[u8],
    value: &[u8],
) -> std::result::Result<OpProof, Unbuilt> {
    let size = *closed
        .sizes
        .get(program)
        .ok_or_else(|| Unbuilt::Unsized(closed.height, program.to_owned()))?;
    let read = log(program).ok_or_else(|| Unbuilt::Unserved(program.to_owned()))?;
    read.op_proof(size, key, value)
        .await?
        .ok_or_else(|| Unbuilt::Unproven {
            program: program.to_owned(),
            key: String::from_utf8_lossy(key).into_owned(),
            size,
        })
}

#[cfg(test)]
mod tests;
