//! What the node records at each epoch close and each height a later block stamps, with that block,
//! and the headers, packet, low-water, ack and row proofs it builds. Written where `run.rs` applies
//! blocks; read by `/v1/prove` and by the crosspond relay in `relay.rs`, which carries them over halo.
use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use abi::role::crosspond::{
    Acked, CertificateKind, Header, Packet, Proven, ProvenAck, ProvenLow, Settled, StateProof,
    commitment_key, low_key,
};
use abi::{NetworkId, ProgramId, ProgramRoot, Root};
use arc_swap::ArcSwap;
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::Encode as _;
use commonware_consensus::types::Height;
use consensus::{MarshalMailbox, Network};
use node::Node;
use state::{OpProof, RowAt, Serving};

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

impl Closed {
    fn programs(&self) -> std::result::Result<Vec<ProgramRoot>, Unbuilt> {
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

pub struct Closes {
    recent: std::sync::Mutex<BTreeMap<u64, Closed>>,
    closed: ArcSwap<BTreeMap<u64, Arc<Closed>>>,
    opened: ArcSwap<BTreeMap<u64, Arc<Opened>>>,
    held: ArcSwap<BTreeMap<NetworkId, u64>>,
    kept: History,
    proven_closes: std::num::NonZeroUsize,
}

impl Closes {
    pub(crate) fn load(kept: History, proven_closes: std::num::NonZeroUsize) -> Result<Closes> {
        let mut closed = BTreeMap::new();
        for record in kept.closes()? {
            let record: Closed = abi::decode(&record).map_err(|refusal| {
                Error::Corrupt(format!(
                    "a kept epoch-close record does not decode: {}",
                    refusal.sentence
                ))
            })?;
            closed.insert(record.height, Arc::new(record));
        }
        let mut opened = BTreeMap::new();
        for record in kept.openings()? {
            let record: Opened = abi::decode(&record).map_err(|refusal| {
                Error::Corrupt(format!(
                    "a kept epoch-opening record does not decode: {}",
                    refusal.sentence
                ))
            })?;
            opened.insert(record.height, Arc::new(record));
        }
        Ok(Closes {
            recent: std::sync::Mutex::default(),
            closed: ArcSwap::from_pointee(closed),
            opened: ArcSwap::from_pointee(opened),
            held: ArcSwap::default(),
            kept,
            proven_closes,
        })
    }

    fn snapshot<E: Context>(node: &Node<E>, network: &Network, height: u64) -> Result<Closed> {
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
    ) -> Result<()> {
        let closed = Closes::snapshot(node, network, height)?;
        if network.closes_an_epoch(height) {
            for (_, commitment) in node.host().store().commitments() {
                commitment
                    .hold(self.proven_closes)
                    .map_err(host::Error::from)?;
            }
            self.recalled().clear();
        }
        self.keep(closed)
    }

    fn recalled(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, Closed>> {
        self.recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn remember<E: Context>(
        &self,
        node: &Node<E>,
        network: &Network,
        height: u64,
    ) -> Result<()> {
        let closed = Closes::snapshot(node, network, height)?;
        self.hold_back(closed);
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
        self.kept.keep_close(closed.height, abi::encode(&closed))?;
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
        for height in between {
            self.kept.forget_close(height)?;
        }
        Ok(())
    }

    pub(crate) fn open(&self, opened: Opened) -> Result<bool> {
        let recalled = self.recall(opened.height);
        let closed = recalled.is_some() || self.at(opened.height).is_some();
        if !closed {
            return Ok(false);
        }
        self.kept
            .keep_opening(opened.height, abi::encode(&opened))?;
        let opened = Arc::new(opened);
        self.opened.rcu(|openings| {
            let mut openings = BTreeMap::clone(openings);
            openings.insert(opened.height, opened.clone());
            openings
        });
        if let Some(recalled) = recalled {
            self.keep(recalled)?;
        }
        Ok(true)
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

    pub fn of(&self, epoch: u64) -> Option<Arc<Closed>> {
        let closes = self.closed.load();
        closes
            .values()
            .find(|closed| closed.epoch == epoch)
            .cloned()
    }

    pub fn at(&self, height: u64) -> Option<Arc<Closed>> {
        self.closed.load().get(&height).cloned()
    }

    pub(crate) fn held(
        &self,
        link: NetworkId,
        height: u64,
        links: impl IntoIterator<Item = NetworkId>,
    ) -> Result<()> {
        self.held.rcu(|held| {
            let mut held = BTreeMap::clone(held);
            held.insert(link, height);
            held
        });
        let Some(floor) = floor(&self.held.load(), links) else {
            return Ok(());
        };
        self.forget_before(floor)
    }

    pub(crate) fn forget_before(&self, floor: u64) -> Result<()> {
        self.closed
            .rcu(|closes| BTreeMap::clone(closes).split_off(&floor));
        self.opened
            .rcu(|openings| BTreeMap::clone(openings).split_off(&floor));
        self.kept.forget_closes_before(floor)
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

fn floor(
    held: &BTreeMap<NetworkId, u64>,
    links: impl IntoIterator<Item = NetworkId>,
) -> Option<u64> {
    let epochs: Option<Vec<u64>> = links
        .into_iter()
        .map(|link| held.get(&link).copied())
        .collect();
    epochs?.into_iter().min()
}

#[derive(Debug, thiserror::Error)]
pub enum Unbuilt {
    #[error("this node holds no block at height {0}")]
    Block(u64),
    #[error("this node holds no certificate for height {0}")]
    Certificate(u64),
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

pub async fn header<E: Context>(
    marshal: &MarshalMailbox,
    serving: impl Fn(&str) -> Option<Arc<Serving<E>>>,
    closed: &Closed,
    program: &str,
) -> std::result::Result<Header, Unbuilt> {
    let next = closed.height + 1;
    let block = marshal
        .get_block(Height::new(next))
        .await
        .ok_or(Unbuilt::Block(next))?;
    let certificate = marshal
        .get_finalization(Height::new(next))
        .await
        .ok_or(Unbuilt::Certificate(next))?;
    let opened = Opened {
        height: closed.height,
        block: block.encode().to_vec(),
        certificate: certificate.encode().to_vec(),
    };
    header_of(&serving, closed, &opened, program).await
}

pub async fn header_of<E: Context>(
    serving: &impl Fn(&str) -> Option<Arc<Serving<E>>>,
    closed: &Closed,
    opened: &Opened,
    program: &str,
) -> std::result::Result<Header, Unbuilt> {
    let (roots, roots_proof) =
        light::roots::open(&closed.programs()?, &[host::NETWORK, program])
            .ok_or_else(|| Unbuilt::Unrooted(closed.height, program.to_owned()))?;
    let key = host::epoch_validators(closed.epoch);
    let value = abi::encode(&closed.validators);
    let OpProof { location, proof } = prove(serving, closed, host::NETWORK, &key, &value).await?;
    Ok(Header {
        kind: CertificateKind::Ed25519SimplexFinalize,
        block: opened.block.clone(),
        certificate: opened.certificate.clone(),
        roots,
        roots_proof,
        validators: closed.validators.clone(),
        validators_proof: StateProof { location, proof },
    })
}

pub async fn proven<E: Context>(
    serving: impl Fn(&str) -> Option<Arc<Serving<E>>>,
    closed: &Closed,
    program: &str,
    packet: Packet,
) -> std::result::Result<Proven, Unbuilt> {
    let key = commitment_key(&packet.destination, packet.seq);
    let value = abi::encode(&packet);
    let OpProof { location, proof } = prove(&serving, closed, program, &key, &value).await?;
    Ok(Proven {
        packet,
        proof: StateProof { location, proof },
    })
}

pub async fn low<E: Context>(
    serving: &impl Fn(&str) -> Option<Arc<Serving<E>>>,
    closed: &Closed,
    program: &str,
    to: &NetworkId,
    n: u64,
) -> std::result::Result<Option<ProvenLow>, Unbuilt> {
    match prove(serving, closed, program, &low_key(to, n), &[]).await {
        Ok(OpProof { location, proof }) => Ok(Some(ProvenLow {
            n,
            proof: StateProof { location, proof },
        })),
        Err(Unbuilt::Unproven { .. }) => Ok(None),
        Err(unbuilt) => Err(unbuilt),
    }
}

pub struct Asked<'a> {
    pub program: &'a str,
    pub rows: Vec<(Vec<u8>, Vec<u8>)>,
}

pub async fn acked<E: Context>(
    closes: &Closes,
    serving: &impl Fn(&str) -> Option<Arc<Serving<E>>>,
    asked: Asked<'_>,
) -> std::result::Result<Acked, Unbuilt> {
    let Asked { program, rows } = asked;
    let (closed, opened) = closes.newest_opened().ok_or(Unbuilt::Unopened)?;
    let header = Some(header_of(serving, &closed, &opened, program).await?);
    let mut acks = Vec::new();
    for (key, value) in rows {
        let Ok(settled) = abi::decode::<Settled>(&value) else {
            continue;
        };
        let proof = match prove(serving, &closed, program, &key, &value).await {
            Ok(OpProof { location, proof }) => StateProof { location, proof },
            Err(Unbuilt::Unproven { .. }) => continue,
            Err(unbuilt) => return Err(unbuilt),
        };
        acks.push(ProvenAck { settled, proof });
    }
    Ok(Acked {
        height: closed.height,
        header,
        acks,
    })
}

pub async fn rows<E: Context>(
    closes: &Closes,
    serving: &impl Fn(&str) -> Option<Arc<Serving<E>>>,
    asked: light::Prove,
) -> std::result::Result<light::Proved, Unbuilt> {
    let (closed, opened) = closes.newest_opened().ok_or(Unbuilt::Unopened)?;
    let light::Prove { program, rows } = asked;
    let header = header_of(serving, &closed, &opened, &program).await?;
    let size = *closed
        .sizes
        .get(&program)
        .ok_or_else(|| Unbuilt::Unsized(closed.height, program.clone()))?;
    let log = serving(&program).ok_or_else(|| Unbuilt::Unserved(program.clone()))?;
    let pages = Some(NonZeroU64::MIN);
    let mut proven = Vec::with_capacity(rows.len());
    for light::Asked { key, value, before } in rows {
        let read = match &value {
            Some(prefix) => log.row_starting(size, &key, prefix, before, pages).await?,
            None => log.row_at(size, &key, None, before, pages).await?,
        };
        proven.push(light::Proven {
            key,
            found: found(read),
        });
    }
    Ok(light::Proved {
        header,
        rows: proven,
    })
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

async fn prove<E: Context>(
    serving: &impl Fn(&str) -> Option<Arc<Serving<E>>>,
    closed: &Closed,
    program: &str,
    key: &[u8],
    value: &[u8],
) -> std::result::Result<OpProof, Unbuilt> {
    let size = *closed
        .sizes
        .get(program)
        .ok_or_else(|| Unbuilt::Unsized(closed.height, program.to_owned()))?;
    let log = serving(program).ok_or_else(|| Unbuilt::Unserved(program.to_owned()))?;
    log.op_proof(size, key, value)
        .await?
        .ok_or_else(|| Unbuilt::Unproven {
            program: program.to_owned(),
            key: String::from_utf8_lossy(key).into_owned(),
            size,
        })
}

pub mod relay;

#[cfg(test)]
mod tests;
