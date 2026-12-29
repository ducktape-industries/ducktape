//! What the marshal keeps on disk: every finalized block with its certificate, the blocks of the
//! rounds in hand, and how far the application got. Once the disk lost some of it, all of it is
//! thrown away and asked of the other members again, or kept where none surely holds the blocks.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::num::{NonZeroU16, NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use abi::Root;
use abi::chain::Tip;
use chain_frame::block::{Block, Digest};
use chain_frame::finalized::{Anchor, Certificate, OwnBlocks, Vouched};
use clock::Context;
use commonware_codec::CodecShared;
use commonware_codec::varint::UInt;
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::Notarization;
use commonware_consensus::types::Epoch;
use commonware_cryptography::Digestible as _;
use commonware_cryptography::certificate::Verifier as _;
use commonware_runtime::buffer::paged::CacheRef;
use commonware_storage::archive::{self, Archive as _, MultiArchive as _, immutable, prunable};
use commonware_storage::journal;
use commonware_storage::metadata::{self, Metadata};
use commonware_storage::translator::TwoCap;
use commonware_utils::sequence::U64;
use disk::{Damage, log_damage};

use super::MarshalError;
use super::stretches::{Begun, Kept, STRETCH, Stretches};
use crate::Network;

pub(super) const ITEMS_PER_SECTION: NonZeroU64 = NonZeroU64::new(1024).expect("nonzero");
pub(super) const BUFFER: NonZeroUsize = NonZeroUsize::new(1 << 16).expect("nonzero");
const PAGE_SIZE: u16 = 1024;
const PAGE_CACHE_PAGES: usize = 64;
const FREEZER_TABLE_INITIAL_SIZE: u32 = 1 << 16;
const FREEZER_TABLE_RESIZE_FREQUENCY: u8 = 4;
const FREEZER_TABLE_RESIZE_CHUNK_SIZE: u32 = 1 << 16;
const FREEZER_VALUE_TARGET_SIZE: u64 = 1 << 26;
const EPOCH_CACHE_BOUNDS: u8 = 0;
const VALUE_LEVEL: u8 = zstd::DEFAULT_COMPRESSION_LEVEL as u8;
const PROCESSED: U64 = U64::new(0xFF);
const CUTOFF_EPOCH: U64 = U64::new(0xFE);
const CUTOFF_VIEW: U64 = U64::new(0xFD);

const RUNNING: &str = "running";
const SUSPECTED: &str = "suspected";
const FOUND: &str = "found";

type Blocks<E> = Stretches<E, Arc<Block>>;

/// The marshal's stores by name, the block it goes on from, and their place if they may be thrown away.
pub struct Stores {
    partition: String,
    applied: u64,
    given_again: Option<PathBuf>,
    begun: Begun,
}

pub(super) struct Opened<E: Context> {
    pub(super) certificates: Stretches<E, Certificate>,
    pub(super) blocks: Blocks<E>,
    pub(super) mark: Option<Mark>,
}

/// The epochs whose rounds are kept, and whether every block of them is read as they open: the
/// marshal reads them past the archives it is lent, so nobody marks one that does not read.
#[derive(Default)]
pub(super) struct Rounds {
    pub(super) epochs: BTreeSet<u64>,
    pub(super) read_through: bool,
}

impl Stores {
    pub fn alone(partition: &str, applied: u64) -> Stores {
        Stores {
            partition: partition.to_owned(),
            applied,
            given_again: None,
            begun: Begun::default(),
        }
    }

    pub fn given_again(partition: &str, applied: u64, runtime: PathBuf) -> Stores {
        Stores {
            given_again: Some(runtime),
            ..Stores::alone(partition, applied)
        }
    }

    pub(super) fn begun(&self) -> &Begun {
        &self.begun
    }

    pub(super) fn prefix(&self) -> String {
        format!("{}-marshal", self.partition)
    }

    pub(super) async fn opened<E: Context>(
        &self,
        context: &E,
        network: &Network,
        anchor: &Anchor,
        pages: &CacheRef,
    ) -> Result<Opened<E>, MarshalError> {
        let Some(runtime) = &self.given_again else {
            let rounds = Rounds::default();
            return Ok(self.open(context, network, anchor, pages, &rounds).await?);
        };
        let mark = Mark::of(runtime, &self.partition);
        let left = mark.left();
        let lost = self.lost(context, runtime, left.damage()).await;
        if lost {
            self.discard(context, runtime, &mark).await?;
        }
        let rounds = Rounds {
            epochs: self.epochs(runtime)?,
            read_through: left != Left::Whole,
        };
        let opened = self.open(context, network, anchor, pages, &rounds).await;
        let mut opened = match opened {
            Ok(opened) => opened,
            Err(error) => {
                mark.told(&error);
                let lost = self.lost(context, runtime, log_damage(&error)).await;
                if !lost {
                    return Err(error.into());
                }
                self.discard(context, runtime, &mark).await?;
                let refilled = context.child("refilled");
                let none = Rounds::default();
                self.open(&refilled, network, anchor, pages, &none).await?
            }
        };
        mark.write(RUNNING)?;
        opened.mark = Some(mark);
        Ok(opened)
    }

    pub(super) async fn open<E: Context>(
        &self,
        context: &E,
        network: &Network,
        anchor: &Anchor,
        pages: &CacheRef,
        rounds: &Rounds,
    ) -> Result<Opened<E>, archive::Error> {
        let floor = self
            .epoch_floor(context.child("cache_floor"), anchor)
            .await?;
        self.progress(context.child("progress"), network, anchor)
            .await?;
        for epoch in rounds.epochs.range(floor.get()..) {
            let context = context.child("rounds").with_attribute("epoch", epoch);
            self.round_blocks(&context, *epoch, pages, rounds.read_through)
                .await?;
        }
        let certificates = Kept {
            prefix: certificates_of(&self.partition),
            pages: pages.clone(),
            codec_config: Scheme::certificate_codec_config_unbounded(),
            compression: None,
            stretch: STRETCH,
            begun: self.begun.clone(),
        };
        let certificates = Stretches::open(context.child("certificates"), certificates).await?;
        let blocks = self.blocks(context, pages).await?;
        Ok(Opened {
            certificates,
            blocks,
            mark: None,
        })
    }

    async fn blocks<E: Context>(
        &self,
        context: &E,
        pages: &CacheRef,
    ) -> Result<Blocks<E>, archive::Error> {
        let blocks = Kept {
            prefix: blocks_of(&self.partition),
            pages: pages.clone(),
            codec_config: (),
            compression: Some(VALUE_LEVEL),
            stretch: STRETCH,
            begun: self.begun.clone(),
        };
        Stretches::open(context.child("blocks"), blocks).await
    }

    async fn epoch_floor<E: Context>(
        &self,
        context: E,
        anchor: &Anchor,
    ) -> Result<Epoch, archive::Error> {
        let config = metadata::Config {
            partition: format!("{}-cache-metadata", self.prefix()),
            codec_config: ((), ()),
        };
        let bounds = Metadata::<E, u8, (Epoch, Epoch)>::init(context, config).await?;
        if let Some((floor, _)) = bounds.get(&EPOCH_CACHE_BOUNDS) {
            return Ok(*floor);
        }
        let Anchor::Finalized(certificate) = anchor else {
            return Ok(Epoch::zero());
        };
        let floor = certificate.proposal.round.epoch();
        bounds.put_sync(EPOCH_CACHE_BOUNDS, (floor, floor)).await?;
        Ok(floor)
    }

    async fn progress<E: Context>(
        &self,
        context: E,
        network: &Network,
        anchor: &Anchor,
    ) -> Result<(), archive::Error> {
        let config = metadata::Config {
            partition: format!("{}-application-metadata", self.prefix()),
            codec_config: (),
        };
        let mut progress = Metadata::<E, U64, UInt<u64>>::init(context, config).await?;
        let kept = |key| progress.get(&key).map(|value| value.0);
        let processed = kept(PROCESSED);
        let cutoff = kept(CUTOFF_EPOCH).map(|epoch| (epoch, kept(CUTOFF_VIEW).unwrap_or(u64::MAX)));
        let floor = match anchor {
            Anchor::Finalized(certificate) => Some(certificate.proposal.round),
            Anchor::Genesis(_) => None,
        };
        let floor = floor.map(|round| (round.epoch().get(), round.view().get()));
        let reached = network.epoch_after(self.applied);
        let handed_more = processed.is_some_and(|processed| processed > self.applied);
        let anchored_past = floor.is_some_and(|(epoch, _)| epoch > reached);
        let goes_back = handed_more || anchored_past;
        if !goes_back {
            return Ok(());
        }
        progress.put(PROCESSED, UInt(self.applied));
        if let Some((epoch, view)) = floor.filter(|floor| cutoff < Some(*floor)) {
            progress.put(CUTOFF_EPOCH, UInt(epoch));
            progress.put(CUTOFF_VIEW, UInt(view));
        }
        progress.sync().await?;
        tracing::warn!(
            target: "ducktape::consensus",
            event = "marshal_set_back",
            processed,
            applied = self.applied,
            "the node keeps less than the marshal had handed it; the marshal hands it the blocks after that once more"
        );
        Ok(())
    }

    async fn round_blocks<E: Context>(
        &self,
        context: &E,
        epoch: u64,
        pages: &CacheRef,
        through: bool,
    ) -> Result<(), archive::Error> {
        let partition = |name| format!("{}{epoch}-{name}", self.rounds());
        for name in ["verified", "notarized", "certified"] {
            let context = context.child(name);
            let store = round_store::<E, Arc<Block>>(context, &partition(name), pages, ()).await?;
            reads(&store, through).await?;
        }
        let codec = Scheme::certificate_codec_config_unbounded();
        let (name, kept) = ("notarizations", partition("notarizations"));
        let store = round_store::<E, Notarization<Scheme, Digest>>(
            context.child(name),
            &kept,
            pages,
            codec,
        );
        reads(&store.await?, through).await?;
        let (name, kept) = ("finalizations", partition("finalizations"));
        let store = round_store::<E, Certificate>(context.child(name), &kept, pages, codec);
        reads(&store.await?, through).await
    }

    async fn in_hand<E: Context>(
        &self,
        context: &E,
        runtime: &Path,
        pages: &CacheRef,
    ) -> Result<BTreeMap<u64, BTreeMap<Digest, Arc<Block>>>, archive::Error> {
        let mut in_hand = BTreeMap::<u64, BTreeMap<Digest, Arc<Block>>>::new();
        let unread = |error: io::Error| journal::Error::Runtime(error.into());
        let epochs = self.epochs(runtime).map_err(unread)?;
        for epoch in epochs {
            let context = context.child("in_hand").with_attribute("epoch", epoch);
            for name in ["verified", "notarized"] {
                let partition = format!("{}{epoch}-{name}", self.rounds());
                let context = context.child(name);
                let store = round_store::<E, Arc<Block>>(context, &partition, pages, ()).await?;
                for view in views(&store) {
                    for block in store.get_all(view).await?.unwrap_or_default() {
                        let at = in_hand.entry(block.height).or_default();
                        at.insert(block.digest(), block);
                    }
                }
            }
        }
        Ok(in_hand)
    }

    fn rounds(&self) -> String {
        format!("{}-cache-cache-", self.prefix())
    }

    fn partitions(&self, runtime: &Path) -> io::Result<Vec<String>> {
        let ours = [
            certificates_of(&self.partition),
            blocks_of(&self.partition),
            self.prefix(),
        ];
        let ours = ours.map(|store| format!("{store}-"));
        let entries = match fs::read_dir(runtime) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut held = Vec::new();
        for entry in entries {
            let name = entry?.file_name().into_string().ok();
            held.extend(name.filter(|name| ours.iter().any(|store| name.starts_with(store))));
        }
        Ok(held)
    }

    fn epochs(&self, runtime: &Path) -> io::Result<BTreeSet<u64>> {
        let rounds = self.rounds();
        let held = self.partitions(runtime)?;
        let epochs = held.iter().filter_map(|partition| {
            let (epoch, _) = partition.strip_prefix(&rounds)?.split_once('-')?;
            epoch.parse().ok()
        });
        Ok(epochs.collect())
    }

    async fn lost<E: Context>(&self, context: &E, runtime: &Path, damage: Damage) -> bool {
        match damage {
            Damage::None => return false,
            Damage::Found => return true,
            Damage::Suspected => {}
        }
        let held = self.partitions(runtime);
        let held = held.map(|held| held.iter().map(|name| runtime.join(name)).collect());
        let reading = context.child("reading").dedicated();
        let refuses = reading.spawn(move |_| async move { disk::refuses(held?) });
        let said = match refuses.await {
            Ok(Ok(refuses)) => return refuses,
            Ok(Err(error)) => error.to_string(),
            Err(error) => error.to_string(),
        };
        tracing::warn!(
            target: "ducktape::consensus",
            event = "marshal_unread",
            error = said,
            "the marshal's stores could not be read through to tell whether the disk holds them; they are kept"
        );
        false
    }

    async fn discard<E: Context>(
        &self,
        context: &E,
        runtime: &Path,
        mark: &Mark,
    ) -> io::Result<()> {
        mark.write(FOUND)?;
        for partition in self.partitions(runtime)? {
            let removed = context.remove(&partition, None).await;
            removed.map_err(io::Error::other)?;
        }
        tracing::warn!(
            target: "ducktape::consensus",
            event = "marshal_discarded",
            partition = self.partition,
            "the disk lost some of the finalized blocks this node keeps; it asks the other members for them again"
        );
        Ok(())
    }
}

/// The blocks this node keeps, finalized or of the rounds in hand, read before its marshal takes them.
pub struct Finalized<E: Context> {
    archived: Blocks<E>,
    in_hand: BTreeMap<u64, BTreeMap<Digest, Arc<Block>>>,
}

impl<E: Context> Finalized<E> {
    pub async fn open(context: &E, partition: &str, runtime: &Path) -> Option<Finalized<E>> {
        let left = Mark::of(runtime, partition).left();
        if let Left::Damaged(_) = left {
            return None;
        }
        let pages = page_cache();
        let stores = Stores::alone(partition, 0);
        let archived = stores.blocks(context, &pages).await;
        let archived = archived.map_err(|error| unread(&error)).ok()?;
        let in_hand = stores.in_hand(context, runtime, &pages).await;
        Some(Finalized {
            archived,
            in_hand: in_hand.map_err(|error| unread(&error)).unwrap_or_default(),
        })
    }

    async fn block(&self, height: u64) -> Option<Arc<Block>> {
        let read = self.archived.read(archive::Identifier::Index(height)).await;
        let archived = read.map_err(|error| unread(&error)).ok()?;
        archived.or_else(|| self.alone_at(height))
    }

    fn alone_at(&self, height: u64) -> Option<Arc<Block>> {
        let blocks = self.in_hand.get(&height)?;
        let mut blocks = blocks.values();
        let first = blocks.next()?;
        blocks.next().is_none().then(|| first.clone())
    }

    fn newest(&self) -> Option<u64> {
        let in_hand = self.in_hand.last_key_value().map(|(height, _)| *height);
        self.archived.held().last().max(in_hand)
    }

    async fn settled(&self, height: u64) -> Option<Root> {
        for later in height + 1..=self.newest()? {
            let block = self.block(later).await?;
            let newest = block.records().last().map(|(_, settled)| settled);
            match newest.filter(|settled| settled.height >= height) {
                Some(settled) if settled.height == height => return Some(Root(settled.root)),
                Some(_) => return None,
                None => {}
            }
        }
        None
    }

    pub async fn close(self) {
        if let Err(error) = self.archived.close().await {
            unread(&error);
        }
    }

    #[cfg(feature = "sim")]
    pub async fn keep(self, kept: &[Block]) -> Finalized<E> {
        let mut blocks = self.archived;
        for block in kept {
            let (height, id, block) = (block.height, block.digest(), Arc::new(block.clone()));
            let put = blocks.add(height, id, &block).await;
            blocks = put.expect("a finalized block is kept");
        }
        let blocks = blocks.flush().await.expect("finalized blocks are kept");
        Finalized {
            archived: blocks,
            in_hand: self.in_hand,
        }
    }
}

impl<E: Context> OwnBlocks for Finalized<E> {
    fn holds(&self, from: u64, to: u64) -> bool {
        let (held_to, _) = self.archived.held().next_gap(from);
        let mut past_the_archive = held_to.map_or(from, |held_to| held_to + 1)..=to;
        past_the_archive.all(|height| self.in_hand.contains_key(&height))
    }

    fn vouched(&self, tip: Tip, root: Root) -> Pin<Box<dyn Future<Output = Vouched> + Send + '_>> {
        Box::pin(async move {
            let own = self.block(tip.height).await;
            let held = own.is_some_and(|block| block.tip() == tip);
            if !held {
                return Vouched::Unheld;
            }
            match self.settled(tip.height).await {
                Some(expected) if expected != root => Vouched::Apart { expected },
                Some(_) | None => Vouched::Held,
            }
        })
    }
}

fn unread(error: &archive::Error) {
    tracing::warn!(
        target: "ducktape::consensus",
        event = "finalized_unread",
        %error,
        "the finalized blocks this node keeps do not read, so they say nothing of its state"
    );
}

/// How the last run left the stores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Left {
    Whole,
    CutOff,
    Damaged(Damage),
}

impl Left {
    fn damage(self) -> Damage {
        match self {
            Left::Whole | Left::CutOff => Damage::None,
            Left::Damaged(damage) => damage,
        }
    }
}

/// A file beside the stores that says how the run using them stands. The marshal's actor panics on
/// a read that fails, and the process with it, so the damage is written here for the next start.
#[derive(Clone)]
pub(crate) struct Mark(PathBuf);

impl Mark {
    fn of(runtime: &Path, partition: &str) -> Mark {
        Mark(runtime.join(format!("{partition}-marshal.mark")))
    }

    pub(super) fn left(&self) -> Left {
        let said = match fs::read_to_string(&self.0) {
            Ok(said) => said,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Left::Whole,
            Err(_) => return Left::Damaged(Damage::Suspected),
        };
        match said.as_str() {
            RUNNING => Left::CutOff,
            FOUND => Left::Damaged(Damage::Found),
            _ => Left::Damaged(Damage::Suspected),
        }
    }

    fn write(&self, says: &str) -> io::Result<()> {
        fs::write(&self.0, says)
    }

    pub(crate) fn told(&self, error: &archive::Error) {
        let says = match log_damage(error) {
            Damage::None => return,
            Damage::Suspected => SUSPECTED,
            Damage::Found => FOUND,
        };
        let known = self.left() == Left::Damaged(Damage::Found);
        if known {
            return;
        }
        let marked = self.write(says).is_ok();
        tracing::error!(
            target: "ducktape::consensus",
            event = "marshal_damaged",
            %error,
            damage = says,
            marked,
            "a store of finalized blocks did not read; the next start asks the other members for them again if the disk lost it"
        );
    }

    pub(super) fn ended(&self) {
        let whole = self.left() == Left::CutOff;
        if whole {
            let _ = fs::remove_file(&self.0);
        }
    }
}

pub(super) fn page_cache() -> CacheRef {
    CacheRef::new(
        NonZeroU16::new(PAGE_SIZE).expect("nonzero"),
        NonZeroUsize::new(PAGE_CACHE_PAGES).expect("nonzero"),
    )
}

type Round<E, V> = prunable::Archive<TwoCap, E, Digest, V>;

async fn round_store<E: Context, V: CodecShared>(
    context: E,
    partition: &str,
    pages: &CacheRef,
    codec_config: V::Cfg,
) -> Result<Round<E, V>, archive::Error> {
    let config = prunable::Config {
        translator: TwoCap,
        metadata_partition: format!("{partition}-metadata"),
        key_partition: format!("{partition}-key"),
        key_page_cache: pages.clone(),
        value_partition: format!("{partition}-value"),
        items_per_section: ITEMS_PER_SECTION,
        compression: None,
        codec_config,
        replay_buffer: BUFFER,
        key_write_buffer: BUFFER,
        value_write_buffer: BUFFER,
    };
    prunable::Archive::init(context, config).await
}

fn views<E: Context, V: CodecShared>(store: &Round<E, V>) -> Vec<u64> {
    store.ranges().flat_map(|(from, to)| from..=to).collect()
}

async fn reads<E: Context, V: CodecShared>(
    store: &Round<E, V>,
    through: bool,
) -> Result<(), archive::Error> {
    if !through {
        return Ok(());
    }
    for view in views(store) {
        store.get_all(view).await?;
    }
    Ok(())
}

fn certificates_of(network: &str) -> String {
    format!("{network}-certificates")
}

fn blocks_of(network: &str) -> String {
    format!("{network}-blocks-z")
}

/// Whether a partition of the runtime's storage holds finalized blocks of `network`, or their
/// certificates.
pub fn holds_finalized(network: &str, partition: &str) -> bool {
    [certificates_of(network), blocks_of(network)]
        .iter()
        .filter_map(|store| partition.strip_prefix(store))
        .any(|rest| rest.starts_with('-'))
}

pub(super) fn archive_config<C>(
    prefix: &str,
    page_cache: CacheRef,
    codec_config: C,
    compression: Option<u8>,
) -> immutable::Config<C> {
    immutable::Config {
        metadata_partition: format!("{prefix}-metadata"),
        freezer_table_partition: format!("{prefix}-table"),
        freezer_table_initial_size: FREEZER_TABLE_INITIAL_SIZE,
        freezer_table_resize_frequency: FREEZER_TABLE_RESIZE_FREQUENCY,
        freezer_table_resize_chunk_size: FREEZER_TABLE_RESIZE_CHUNK_SIZE,
        freezer_key_partition: format!("{prefix}-keys"),
        freezer_key_page_cache: page_cache,
        freezer_value_partition: format!("{prefix}-values"),
        freezer_value_target_size: FREEZER_VALUE_TARGET_SIZE,
        freezer_value_compression: compression,
        ordinal_partition: format!("{prefix}-ordinal"),
        items_per_section: ITEMS_PER_SECTION,
        codec_config,
        replay_buffer: BUFFER,
        freezer_key_write_buffer: BUFFER,
        freezer_value_write_buffer: BUFFER,
        ordinal_write_buffer: BUFFER,
    }
}
