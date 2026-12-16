//! The first imported protocol is a single decision outside the rolling history window.
//! Prove its immutable row at the close, then seal it with exactly the next block.
use std::sync::Arc;

use abi::{ProgramId, role};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::Encode as _;
use commonware_consensus::types::Height;
use commonware_cryptography::Digestible as _;
use consensus::{Certificate, MarshalMailbox, Network};
use fluent31::WriteBatch;
use host::Layer;
use node::{Block, Node};
use state::Serving;
use valset_contract::protocol::{START, Start, after_opening};

use super::History;
use crate::crosspond::{self, Closed, Closes, Witness};
use crate::wire::{ProtocolAt, ProtocolProof};
use crate::{Context, Descriptor, DescriptorChain as _, Error, Result, offload};

#[cfg(test)]
mod tests;

const WAITING: &[u8] = b"protocol/close";
const SEALED: &[u8] = b"protocol/proof";

#[derive(BorshDeserialize, BorshSerialize)]
struct Waiting {
    at: ProtocolAt,
    parent: [u8; 32],
    root: [u8; 32],
    epoch_length: u64,
    place: ProgramId,
    witness: Witness,
    row: light::Proven,
}

struct Capture<E: Context> {
    epoch_length: u64,
    at: ProtocolAt,
    parent: [u8; 32],
    root: [u8; 32],
    place: ProgramId,
    value: Vec<u8>,
    closed: Closed,
    network: Arc<Serving<E>>,
    validators: Arc<Serving<E>>,
}

fn target(start: &Start, epoch_length: u64) -> Option<ProtocolAt> {
    let Start::Imported { at, proposal } = start else {
        return None;
    };
    if proposal.founding.epoch_length != epoch_length {
        return None;
    }
    let opening = after_opening(*at, epoch_length)?.checked_sub(1)?;
    Some(ProtocolAt {
        network: String::from_utf8(proposal.network.clone()).ok()?,
        genesis: proposal.founding.genesis,
        close: opening.checked_sub(1)?,
        opening,
    })
}

impl<E: Context> Capture<E> {
    fn at_close(
        node: &Node<E>,
        network: &Network,
        descriptor: &Descriptor,
    ) -> Result<Option<Self>> {
        let source = node.host().source();
        let validators = source.role(role::VALIDATORS)?;
        let Some(place) = source.place_of(validators) else {
            return Ok(None);
        };
        let Some(value) = source
            .view(Layer::Confirmed)
            .get(&place, &START.key())
            .map_err(host::Error::from)?
        else {
            return Ok(None);
        };
        let Ok(start) = abi::decode::<Start>(&value) else {
            return Ok(None);
        };
        let Some(at) = target(&start, network.epoch_length) else {
            return Ok(None);
        };
        let tip = node.tip()?;
        let ours =
            at.network == descriptor.network && at.genesis == descriptor.genesis_block().digest().0;
        let due = ours && at.close == tip.height;
        if !due {
            return Ok(None);
        }
        let log = |name: &str| {
            node.host()
                .store()
                .commitment(name)
                .map(|log| log.serving())
                .ok_or_else(|| Error::Corrupt(format!("the protocol close lacks {name}'s log")))
        };
        Ok(Some(Self {
            epoch_length: network.epoch_length,
            parent: tip.id,
            root: node.host().root()?.0,
            at,
            validators: log(&place)?,
            network: log(host::NETWORK)?,
            place,
            value,
            closed: Closes::<()>::snapshot(node, network, tip.height)?,
        }))
    }

    async fn prove(self) -> Result<Waiting> {
        let serving = |program: &str| match program {
            host::NETWORK => Some(self.network.clone()),
            name if name == self.place => Some(self.validators.clone()),
            _ => None,
        };
        let key = START.key();
        let witness = crosspond::witness(&serving, &self.closed, &self.place)
            .await
            .map_err(unbuilt)?;
        let state::OpProof { location, proof } =
            crosspond::prove(&serving, &self.closed, &self.place, &key, &self.value)
                .await
                .map_err(unbuilt)?;
        let found = light::Found::Written {
            value: self.value,
            proof: light::StateProof { location, proof },
        };
        Ok(Waiting {
            parent: self.parent,
            root: self.root,
            epoch_length: self.epoch_length,
            at: self.at,
            place: self.place,
            witness,
            row: light::Proven { key, found },
        })
    }
}

fn unbuilt(error: crosspond::Unbuilt) -> Error {
    Error::Corrupt(format!(
        "could not retain the first protocol decision: {error}"
    ))
}

impl Waiting {
    fn seal(self, block: &Block, certificate: &Certificate) -> Result<Option<ProtocolProof>> {
        let follows = block.height == self.at.opening && block.parent.0 == self.parent;
        if !follows {
            return Err(Error::Corrupt(
                "the protocol opening is not the close's child".into(),
            ));
        }
        let mut stamps = block.records();
        let Some((index, stamp)) = stamps.next() else {
            return Ok(None);
        };
        let exact = stamp.height == self.at.close && stamp.root == self.root;
        let last = index + 1 == block.frames.len();
        let settled = exact && last;
        if !settled {
            return Err(Error::Corrupt(
                "the protocol opening does not settle its close".into(),
            ));
        }
        let header = self
            .witness
            .header(block.encode().to_vec(), certificate.encode().to_vec());
        let proved = light::Proved {
            header,
            rows: vec![self.row],
        };
        let local = light::Trust {
            network: self.at.network,
            epoch_length: self.epoch_length,
            epoch: self.at.opening / self.epoch_length,
            validators: proved.header.validators.clone(),
        };
        local
            .read(&self.place, &proved)
            .map_err(|error| Error::Corrupt(format!("invalid protocol proof: {error}")))?;
        Ok(Some(ProtocolProof {
            place: self.place,
            proved,
        }))
    }
}

impl History {
    pub(crate) fn protocol_close<E: Context>(
        &self,
        node: &Node<E>,
        network: &Network,
        descriptor: &Descriptor,
    ) -> Result<impl Future<Output = Result<()>> + Send + 'static> {
        let capture = Capture::at_close(node, network, descriptor)?;
        let kept = self.clone();
        Ok(async move {
            if let Some(capture) = capture {
                kept.prepare(capture.prove().await?).await?;
            }
            Ok(())
        })
    }

    async fn prepare(&self, waiting: Waiting) -> Result<()> {
        let kept = self.clone();
        offload(move || kept.db.put(WAITING, abi::encode(&waiting))).await??;
        Ok(())
    }

    fn waiting(&self) -> Result<Option<Waiting>> {
        self.db
            .get(WAITING)?
            .map(|bytes| abi::decode(&bytes).map_err(Error::Decode))
            .transpose()
    }

    pub(crate) async fn recover_protocol(
        &self,
        marshal: &MarshalMailbox,
        height: u64,
    ) -> Result<()> {
        let kept = self.clone();
        let Some(waiting) = offload(move || kept.waiting()).await?? else {
            return Ok(());
        };
        let opening = waiting.at.opening;
        if opening > height {
            return Ok(());
        }
        let Some(block) = marshal.get_block(Height::new(opening)).await else {
            tracing::error!(
                height = opening,
                "the first protocol opening block is not held"
            );
            return Ok(());
        };
        let certificate = marshal.get_finalization(Height::new(opening)).await;
        self.finish(waiting, &block, certificate.as_ref()).await
    }

    pub(crate) async fn protocol_opening(
        &self,
        block: &Block,
        certificate: Option<&Certificate>,
    ) -> Result<()> {
        let kept = self.clone();
        let Some(waiting) = offload(move || kept.waiting()).await?? else {
            return Ok(());
        };
        self.finish(waiting, block, certificate).await
    }

    async fn finish(
        &self,
        waiting: Waiting,
        block: &Block,
        certificate: Option<&Certificate>,
    ) -> Result<()> {
        let at = waiting.at.clone();
        if at.opening != block.height {
            return Ok(());
        }
        let Some(certificate) = certificate else {
            tracing::error!(
                height = at.opening,
                "the first protocol opening lacks a finalization certificate"
            );
            return Ok(());
        };
        let proof = waiting.seal(block, certificate)?;
        let kept = self.clone();
        offload(move || {
            let mut batch = WriteBatch::new();
            if let Some(proof) = proof {
                batch.put(SEALED, abi::encode(&(at, proof)));
            } else {
                tracing::error!(
                    height = at.opening,
                    "the first protocol opening carried no settlement; no proof is available"
                );
            }
            batch.delete(WAITING);
            kept.db.write(batch)
        })
        .await??;
        Ok(())
    }

    pub(crate) async fn protocol_at(&self, asked: ProtocolAt) -> Result<Option<ProtocolProof>> {
        let kept = self.clone();
        offload(move || {
            let Some(bytes) = kept.db.get(SEALED)? else {
                return Ok(None);
            };
            let (at, proof): (ProtocolAt, ProtocolProof) =
                abi::decode(&bytes).map_err(Error::Decode)?;
            Ok((at == asked).then_some(proof))
        })
        .await?
    }
}
