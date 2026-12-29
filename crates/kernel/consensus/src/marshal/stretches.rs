//! One of the marshal's two archives, the finalized blocks or their certificates, in stretches of
//! heights. An immutable archive lets go of nothing but the whole of itself, so each stretch is an
//! archive of its own and the oldest goes at once. The archive from before stretches has no number:
//! it takes every height until a numbered one begins, and goes as the oldest of them.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use chain_frame::block::{Block, Digest};
use chain_frame::finalized::Certificate;
use clock::Context;
use commonware_codec::{CodecShared, RangeCfg};
use commonware_consensus::marshal::store::{Blocks, Certificates};
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::types::Height;
use commonware_runtime::buffer::paged::CacheRef;
use commonware_runtime::{Error, Handle};
use commonware_storage::archive::{self, Archive as _, Identifier, immutable};
use commonware_storage::metadata::{self, Metadata};
use commonware_storage::rmap::RMap;
use futures::FutureExt as _;

use super::stores::archive_config;

/// The heights of one stretch.
pub(super) const STRETCH: NonZeroU64 = NonZeroU64::new(1 << 16).expect("nonzero");
const LISTED: u8 = 0;

/// A stretch by its number, or the archive from before them, which sorts as the oldest.
type Stretch = Option<u64>;

type Archive<E, V> = immutable::Archive<E, Digest, V>;

/// Where an archive's stretches are kept, and how.
#[derive(Clone)]
pub(super) struct Kept<C> {
    pub(super) prefix: String,
    pub(super) pages: CacheRef,
    pub(super) codec_config: C,
    pub(super) compression: Option<u8>,
    pub(super) stretch: NonZeroU64,
    pub(super) begun: Begun,
}

/// Whether heights go into numbered stretches, which whoever starts the marshal says while it runs.
/// Once a height lies in one it stands for good.
#[derive(Clone, Default)]
pub(crate) struct Begun(Arc<AtomicBool>);

/// The heights an archive holds. Whoever tells of them reads this beside the marshal and asks it nothing.
#[derive(Clone, Default)]
pub struct Held(Arc<RwLock<RMap>>);

pub(crate) struct Stretches<E: Context, V: CodecShared> {
    context: E,
    kept: Kept<V::Cfg>,
    listed: Metadata<E, u8, BTreeSet<Stretch>>,
    archives: BTreeMap<Stretch, Archive<E, V>>,
    unsynced: BTreeSet<Stretch>,
    going: Option<Going>,
    held: Held,
}

/// The stretch let go of last, whose files are removed beside the marshal. It stays listed until they
/// are gone, so one a stop left files of opens again and goes again.
struct Going {
    stretch: Stretch,
    removed: Handle<Result<(), Error>>,
}

impl Begun {
    pub(crate) fn begin(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(crate) fn has(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl Held {
    /// The first height from which on every one through `tip` is held, and so what another member can
    /// ask this node for. It is past `tip` where `tip` itself is not held.
    pub fn whole_from(&self, tip: u64) -> u64 {
        let around = self.read(|held| held.get(tip));
        around.map_or(tip + 1, |(from, _)| from)
    }

    fn read<T>(&self, read: impl FnOnce(&RMap) -> T) -> T {
        read(&self.0.read().expect("the held heights are never poisoned"))
    }

    fn change(&self, change: impl FnOnce(&mut RMap)) {
        change(&mut self.0.write().expect("the held heights are never poisoned"));
    }

    fn holds(&self, height: u64) -> bool {
        self.read(|held| held.get(height)).is_some()
    }

    pub(super) fn next_gap(&self, height: u64) -> (Option<u64>, Option<u64>) {
        self.read(|held| held.next_gap(height))
    }

    pub(super) fn last(&self) -> Option<u64> {
        self.read(RMap::last_index)
    }
}

impl<E: Context, V: CodecShared> Stretches<E, V> {
    pub(super) async fn open(
        context: E,
        kept: Kept<V::Cfg>,
    ) -> Result<Stretches<E, V>, archive::Error> {
        let config = metadata::Config {
            partition: format!("{}-stretches", kept.prefix),
            codec_config: (RangeCfg::from(..), ()),
        };
        let listed = Metadata::<E, u8, BTreeSet<Stretch>>::init(context.child("listed"), config);
        let listed = listed.await?;
        let from_before = BTreeSet::from([None]);
        let stretches = listed.get(&LISTED).unwrap_or(&from_before).clone();
        if stretches != from_before {
            kept.begun.begin();
        }
        let mut opened = Stretches {
            context,
            kept,
            listed,
            archives: BTreeMap::new(),
            unsynced: BTreeSet::new(),
            going: None,
            held: Held::default(),
        };
        for stretch in stretches {
            let archive = opened.archive(stretch).await?;
            opened.held.change(|held| {
                for (from, to) in archive.ranges() {
                    held.insert_range(from, to);
                }
            });
            opened.archives.insert(stretch, archive);
        }
        Ok(opened)
    }

    pub(super) fn held(&self) -> &Held {
        &self.held
    }

    pub(crate) async fn close(self) -> Result<(), archive::Error> {
        if let Some(going) = self.going {
            going.removed.abort_on_drop().abort().await;
        }
        let closing = self.archives.into_values().map(Archive::close);
        futures::future::try_join_all(closing).await?;
        Ok(())
    }

    async fn archive(&self, stretch: Stretch) -> Result<Archive<E, V>, archive::Error> {
        let context = match stretch {
            Some(number) => self
                .context
                .child("stretch")
                .with_attribute("number", number),
            None => self.context.child("unnumbered"),
        };
        immutable::Archive::init(context, self.config(stretch)).await
    }

    fn config(&self, stretch: Stretch) -> immutable::Config<V::Cfg> {
        let kept = &self.kept;
        let prefix = match stretch {
            Some(number) => format!("{}-{number}", kept.prefix),
            None => kept.prefix.clone(),
        };
        archive_config(
            &prefix,
            kept.pages.clone(),
            kept.codec_config.clone(),
            kept.compression,
        )
    }

    async fn list(mut self, stretches: BTreeSet<Stretch>) -> Result<Self, archive::Error> {
        self.listed = self.listed.put_sync(LISTED, stretches).await?;
        Ok(self)
    }

    fn stretches(&self) -> BTreeSet<Stretch> {
        let going = self.going.iter().map(|going| going.stretch);
        self.archives.keys().copied().chain(going).collect()
    }

    fn number(&self, height: u64) -> u64 {
        height / self.kept.stretch
    }

    /// The stretch that takes a height none holds yet.
    fn taking(&self, height: u64) -> Stretch {
        let number = Some(self.number(height));
        let oldest = self.archives.keys().find(|stretch| stretch.is_some());
        let from_before = self.archives.contains_key(&None)
            && match oldest {
                Some(oldest) => number < *oldest,
                None => !self.kept.begun.has(),
            };
        number.filter(|_| !from_before)
    }

    fn holding(&self, height: u64) -> Option<&Archive<E, V>> {
        let may_hold = [Some(self.number(height)), None];
        let mut open = may_hold
            .iter()
            .filter_map(|stretch| self.archives.get(stretch));
        open.find(|archive| archive.next_gap(height).0.is_some())
    }

    pub(super) async fn add(
        mut self,
        height: u64,
        digest: Digest,
        value: &V,
    ) -> Result<Self, archive::Error> {
        if self.held.holds(height) {
            return Ok(self);
        }
        let stretch = self.taking(height);
        let archive = match self.archives.remove(&stretch) {
            Some(archive) => archive,
            None => {
                let its_files = self.going.take_if(|going| going.stretch == stretch);
                if let Some(going) = its_files {
                    let removed = going.removed.await.flatten();
                    removed.map_err(metadata::Error::from)?;
                }
                let mut stretches = self.stretches();
                stretches.insert(stretch);
                self = self.list(stretches).await?;
                self.archive(stretch).await?
            }
        };
        let archive = archive.put(height, digest, value).await?;
        self.archives.insert(stretch, archive);
        self.unsynced.insert(stretch);
        self.held.change(|held| held.insert(height));
        Ok(self)
    }

    pub(super) async fn flush(mut self) -> Result<Self, archive::Error> {
        while let Some(stretch) = self.unsynced.pop_first() {
            let archive = self.archives.remove(&stretch);
            let archive = archive.expect("a stretch written to is open");
            self.archives.insert(stretch, archive.sync().await?);
        }
        let removed = self.going.as_mut().map(|going| &mut going.removed);
        if let Some(removed) = removed.and_then(|removed| removed.now_or_never()) {
            removed.flatten().map_err(metadata::Error::from)?;
            self.going = None;
            let left = self.stretches();
            self = self.list(left).await?;
        }
        Ok(self)
    }

    pub(super) async fn read(
        &self,
        id: Identifier<'_, Digest>,
    ) -> Result<Option<V>, archive::Error> {
        let digest = match id {
            Identifier::Index(height) => {
                return match self.holding(height) {
                    Some(archive) => archive.get(id).await,
                    None => Ok(None),
                };
            }
            Identifier::Key(digest) => digest,
        };
        for archive in self.archives.values().rev() {
            let read = archive.get(Identifier::Key(digest)).await?;
            if read.is_some() {
                return Ok(read);
            }
        }
        Ok(None)
    }

    /// Lets the oldest stretch go if it lies below `min` whole, and the one before it is gone. The
    /// marshal does not wait for its files: the first archive holds a month of blocks or more.
    fn let_go_below(&mut self, min: u64) {
        let oldest = self.oldest_below(min).filter(|_| self.going.is_none());
        let Some(stretch) = oldest else {
            return;
        };
        let archive = self.archives.remove(&stretch);
        let archive = archive.expect("a stretch let go of is open");
        self.unsynced.remove(&stretch);
        tracing::info!(
            target: "ducktape::consensus",
            event = "blocks_let_go",
            store = self.kept.prefix,
            from = archive.first_index(),
            to = archive.last_index(),
            "the node lets go of its oldest finalized blocks"
        );
        self.held.change(|held| {
            for (from, to) in archive.ranges() {
                held.remove(from, to);
            }
        });
        drop(archive);
        let config = self.config(stretch);
        let context = self.context.child("going");
        let removed = context.spawn(|context| removes(context, config));
        self.going = Some(Going { stretch, removed });
    }

    fn oldest_below(&self, min: u64) -> Option<Stretch> {
        let (stretch, archive) = self.archives.first_key_value()?;
        let is_below = match stretch {
            Some(number) => (number + 1) * self.kept.stretch.get() <= min,
            None => {
                let takes_no_more = self.archives.len() > 1;
                takes_no_more && archive.last_index().is_none_or(|last| last < min)
            }
        };
        is_below.then_some(*stretch)
    }
}

/// Removes an archive whole, each of its folders in one change. What it commits to goes first: without
/// it the archive opens as one that holds nothing, whatever of the rest a stop left.
async fn removes<E: Context, C>(context: E, config: immutable::Config<C>) -> Result<(), Error> {
    let folders = [
        config.metadata_partition,
        config.ordinal_partition,
        config.freezer_key_partition,
        config.freezer_value_partition,
        config.freezer_table_partition,
    ];
    for folder in folders {
        match context.remove(&folder, None).await {
            Ok(()) | Err(Error::PartitionMissing(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

impl<E: Context> Certificates for Stretches<E, Certificate> {
    type BlockDigest = Digest;
    type Commitment = Digest;
    type Scheme = Scheme;
    type Error = archive::Error;

    async fn put(
        self,
        height: Height,
        digest: Digest,
        finalization: &Certificate,
    ) -> Result<Self, archive::Error> {
        self.add(height.get(), digest, finalization).await
    }

    async fn sync(self) -> Result<Self, archive::Error> {
        self.flush().await
    }

    async fn get(&self, id: Identifier<'_, Digest>) -> Result<Option<Certificate>, archive::Error> {
        self.read(id).await
    }

    async fn has(&self, height: Height) -> Result<bool, archive::Error> {
        Ok(self.held.holds(height.get()))
    }

    async fn prune(mut self, min: Height) -> Result<Self, archive::Error> {
        self.let_go_below(min.get());
        Ok(self)
    }

    fn last_index(&self) -> Option<Height> {
        self.held.last().map(Height::new)
    }

    fn ranges_from(&self, from: Height) -> impl Iterator<Item = (Height, Height)> {
        let ranges = self.held.read(|held| {
            let ranges = held.iter_from(from.get());
            let ranges = ranges.map(|(from, to)| (Height::new(*from), Height::new(*to)));
            ranges.collect::<Vec<_>>()
        });
        ranges.into_iter()
    }
}

impl<E: Context> Blocks for Stretches<E, Arc<Block>> {
    type Block = Arc<Block>;
    type Error = archive::Error;

    async fn put(self, digest: Digest, block: &Arc<Block>) -> Result<Self, archive::Error> {
        self.add(block.height, digest, block).await
    }

    async fn sync(self) -> Result<Self, archive::Error> {
        self.flush().await
    }

    async fn get(&self, id: Identifier<'_, Digest>) -> Result<Option<Arc<Block>>, archive::Error> {
        self.read(id).await
    }

    async fn prune(mut self, min: Height) -> Result<Self, archive::Error> {
        self.let_go_below(min.get());
        Ok(self)
    }

    fn missing_items(&self, start: Height, max: usize) -> Vec<Height> {
        let missing = self.held.read(|held| held.missing_items(start.get(), max));
        missing.into_iter().map(Height::new).collect()
    }

    fn next_gap(&self, value: Height) -> (Option<Height>, Option<Height>) {
        let (end, next) = self.held.next_gap(value.get());
        (end.map(Height::new), next.map(Height::new))
    }

    fn last_index(&self) -> Option<Height> {
        self.held.last().map(Height::new)
    }
}
