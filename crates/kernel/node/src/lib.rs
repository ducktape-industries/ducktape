mod flushes;
mod mempool;
pub mod pool;
pub mod room;
mod verified;

use std::collections::BTreeMap;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::Path;
use std::sync::Arc;

use abi::Receipt;
use abi::{Origin, ProgramId, Refusal, kernel::validators};
use commonware_cryptography::Digestible as _;
use commonware_cryptography::ed25519::PublicKey;
use commonware_runtime::Spawner;
use commonware_storage::Context;
use host::protocol::Recovery;
use host::{Applied, Brings, Genesis, Host, Layer, Snapshot, Submission, SubmissionId, Tip};
use state::{Commitment, Storage, View};

pub use chain_frame::{admissible, block, frame, played};

pub use block::{BLOCK_BYTES, Block, Digest, Form, MESSAGE_BYTES, Settled};
pub use clock::{Dates, Steady};
pub use frame::{
    Body, Checked, EGRESS_READ_NAMESPACE, FORWARD_NAMESPACE, FRAME_NAMESPACE, Frame,
    HOLD_NAMESPACE, QUERY_NAMESPACE, READ_NAMESPACE, Signing, verify, verify_egress_read,
    verify_forward, verify_hold, verify_query, verify_read,
};
pub use mempool::{Mempool, Predicted};
pub use verified::Verified;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Host(#[from] host::Error),
    #[error("block {height} does not build on the tip at {tip}")]
    Link { height: u64, tip: u64 },
    #[error("the host returned no receipt for a submission it preconfirmed")]
    Unpredicted,
    #[error("the pool is full and holds its share for whoever the frame is from")]
    Full,
}

impl Error {
    pub fn state_damage(&self) -> disk::Damage {
        match self {
            Error::Host(error) => error.state_damage(),
            Error::Link { .. } | Error::Unpredicted | Error::Full => disk::Damage::None,
        }
    }

    pub fn begins_again(&self) -> bool {
        match self {
            Error::Host(error) => error.begins_again(),
            Error::Link { .. } | Error::Unpredicted | Error::Full => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Sequenced {
    Applied {
        applied: Box<Applied>,
        carried: Vec<Carried>,
    },
    Replayed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carried {
    pub frame: u32,
    pub id: SubmissionId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Client,
    /// A client whose key is none of the network's own, on a network that answers its own alone. What
    /// it gives is held only once its prediction applied: one that would be refused goes into no block.
    Outside,
    /// The member that handed it over.
    Peer(PublicKey),
}

pub use abi::chain::Preconfirm;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken {
    New(Option<Receipt>),
    Held(Option<Receipt>),
    Unanchored,
}

impl Taken {
    pub fn predicted(self, prediction: Receipt) -> Taken {
        match self {
            Taken::New(_) => Taken::New(Some(prediction)),
            Taken::Held(_) => Taken::Held(Some(prediction)),
            Taken::Unanchored => Taken::Unanchored,
        }
    }

    pub fn into_prediction(self) -> Option<Receipt> {
        match self {
            Taken::New(prediction) | Taken::Held(prediction) => prediction,
            Taken::Unanchored => None,
        }
    }
}

pub struct Synced<E>
where
    E: Context + Spawner,
{
    pub height: u64,
    pub commitments: BTreeMap<ProgramId, Commitment<E>>,
}

#[derive(Clone)]
pub enum Rules {
    Kept(Box<Recovery>),
    Answered {
        theirs: Box<Recovery>,
        own: Option<Box<Recovery>>,
    },
    Unrecorded {
        time: u64,
    },
}

pub struct Node<E>
where
    E: Context + Spawner + Dates,
{
    context: E,
    host: Host<E>,
    network: Vec<u8>,
    verified: Verified,
    recovery: Recovery,
}

impl<E> Node<E>
where
    E: Context + Spawner + Dates,
{
    pub async fn found(
        context: E,
        name: &str,
        dir: &Path,
        genesis: Genesis,
    ) -> Result<(Node<E>, Block, Applied)> {
        let block = Block::founded(&genesis.network, genesis.time, &genesis.beginning());
        let recovery = Recovery::founding(&genesis, block.digest().0)?;
        recovery.verify()?;
        let (host, applied) =
            Host::found(context.child("host"), name, dir, block.digest().0, genesis).await?;
        recovery.install(dir)?;
        let node = Node::over(context, host, recovery)?;
        Ok((node, block, applied))
    }

    pub async fn open(context: E, name: &str, dir: &Path, time: u64) -> Result<Node<E>> {
        let storage = Storage::open(&dir.join(host::STATE_DIR)).map_err(host::Error::from)?;
        let recovery = Recovery::of(&storage, dir, time)?;
        let proof = recovery.verify()?;
        if !Recovery::installed(dir) {
            recovery.install(dir)?;
        }
        let now = context.date_ms();
        let opening = context.child("host");
        let host = Host::recover_over(opening, name, dir, storage, Some(proof), now);
        Node::over(context, Box::pin(host).await?, recovery)
    }

    pub async fn adopt_over(
        context: E,
        name: &str,
        parts: host::Parts,
        synced: Synced<E>,
        adoption: &mut state::Adoption<E>,
        rules: Rules,
    ) -> Result<Node<E>> {
        let rows = Host::adopt_rows(
            context.child("host"),
            name,
            parts,
            synced.height,
            synced.commitments,
            adoption,
        )
        .await?;
        let recovery = match rules {
            Rules::Kept(own) => *own,
            Rules::Answered { theirs, own } => match theirs.borne_out(&rows.view())? {
                true => *theirs,
                false => *own.ok_or(host::Error::ProtocolHistory)?,
            },
            Rules::Unrecorded { time } => Recovery::from_rows(&rows.view(), synced.height, time)?,
        };
        let proof = recovery.verify()?;
        let host = Box::pin(rows.host(Some(&proof))).await?;
        Node::over(context, host, recovery)
    }

    pub async fn release(&mut self) -> Result<(host::Parts, state::Adoption<E>)> {
        Ok(self.host.release().await?)
    }

    fn over(context: E, host: Host<E>, recovery: Recovery) -> Result<Node<E>> {
        let network = host.network().to_vec();
        let verified = Verified::new(&network);
        Ok(Node {
            context,
            host,
            network,
            verified,
            recovery,
        })
    }

    pub fn recovery(&self) -> &Recovery {
        &self.recovery
    }

    pub fn host(&self) -> &Host<E> {
        &self.host
    }

    pub fn meter_queries(&mut self, fuel: Option<u64>) {
        self.host.meter_queries(fuel);
    }

    pub fn place_tidy(&self, step_aside: impl FnOnce() + Send + 'static) {
        self.host.place_tidy(step_aside);
    }

    pub fn network(&self) -> &[u8] {
        &self.network
    }

    pub fn verified(&self) -> Verified {
        self.verified.clone()
    }

    pub fn carried(&self, block: &Block) -> Vec<(u32, Submission)> {
        let network = self.network.as_slice();
        let threads = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
        let version = self.host.schedule().version(block.height);
        let check = |frame: &[u8]| frame::verify_at(frame, network, version);
        let admitted = verified::Admitted {
            verified: &self.verified,
            network,
            version,
        };
        verified::carried(&block.frames, admitted, &check, threads)
    }

    pub fn tip(&self) -> Result<Tip> {
        Ok(self.host.tip()?)
    }

    pub fn epoch_length(&self) -> Result<u64> {
        Ok(self.host.epoch_length()?)
    }

    pub fn block_time_ms(&self) -> Result<Option<NonZeroU64>> {
        Ok(self.host.block_time_ms()?)
    }

    pub fn epoch_members(&self, epoch: u64) -> Result<Option<Vec<validators::Member>>> {
        Ok(self.host.epoch_members(epoch)?)
    }

    pub fn epoch_validators(&self, epoch: u64) -> Result<Option<Vec<Vec<u8>>>> {
        Ok(self.host.epoch_validators(epoch)?)
    }

    pub fn now(&self) -> u64 {
        self.context.date_ms()
    }

    pub fn view(&self, layer: Layer) -> View<'_> {
        self.host.view(layer)
    }

    pub async fn close(&mut self) -> Result<()> {
        Ok(self.host.close().await?)
    }

    pub async fn pack_logs(&mut self) -> Result<()> {
        Ok(self.host.pack_logs().await?)
    }

    pub fn sync_code(&mut self) -> Result<()> {
        Ok(self.host.sync_code()?)
    }

    pub async fn learn_renames(&mut self) -> Result<()> {
        let now = self.now();
        Ok(self.host.learn_renames(now).await?)
    }

    pub async fn query(
        &self,
        layer: Layer,
        origin: Origin,
        program: &str,
        request: Vec<u8>,
    ) -> Result<std::result::Result<Vec<u8>, Refusal>> {
        Ok(self
            .host
            .query(layer, self.now(), origin, program, request)
            .await?)
    }

    pub fn snapshot(&self) -> Result<Snapshot<E>> {
        Ok(self.host.snapshot()?)
    }

    pub async fn apply(&mut self, block: &Block) -> Result<Sequenced> {
        self.sequenced(block, None).await
    }

    /// Applies a block as [`Host::apply_bringing`] does.
    pub async fn apply_bringing(
        &mut self,
        block: &Block,
        brings: Arc<dyn Brings>,
    ) -> Result<Sequenced> {
        self.sequenced(block, Some(brings)).await
    }

    async fn sequenced(
        &mut self,
        block: &Block,
        brings: Option<Arc<dyn Brings>>,
    ) -> Result<Sequenced> {
        let tip = self.host.tip()?;
        let is_the_tip = block.height == tip.height && block.digest().0 == tip.id;
        let is_below_the_tip = block.height < tip.height;
        if is_the_tip || is_below_the_tip {
            return Ok(Sequenced::Replayed);
        }
        if !block.links_to(tip) {
            return Err(Error::Link {
                height: block.height,
                tip: tip.height,
            });
        }
        let (mut carried, submissions): (Vec<Carried>, Vec<Submission>) = self
            .carried(block)
            .into_iter()
            .map(|(frame, submission)| {
                let id = submission.id();
                (Carried { frame, id }, submission)
            })
            .unzip();
        let block = host::Block {
            height: block.height,
            id: block.digest().0,
            time: block.time,
            submissions,
        };
        let applied = match brings {
            Some(brings) => self.host.apply_bringing(block, brings).await?,
            None => self.host.apply(block).await?,
        };
        for unbegun in applied.unbegun.iter().rev() {
            carried.remove(*unbegun);
        }
        Ok(Sequenced::Applied {
            applied: Box::new(applied),
            carried,
        })
    }
}
