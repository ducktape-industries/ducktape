use super::{Config, Error};
use crate::{Context, Opening, rmap::RMap};
use commonware_codec::{CodecFixed, FixedSize, Read, ReadExt, Write as CodecWrite};
use commonware_cryptography::{Crc32, crc32};
use commonware_formatting::hex;
use commonware_runtime::{
    Blob, Buf, BufMut, Error as RError, WriteOptions,
    buffer::Write,
    telemetry::metrics::{Counter, MetricsExt as _},
};
use commonware_utils::bitmap::BitMap;
use futures::{FutureExt as _, future::try_join_all};
use std::{
    collections::{BTreeMap, BTreeSet},
    marker::PhantomData,
    sync::{Arc, OnceLock},
};
use tracing::{debug, warn};

/// Value stored in the index file.
#[derive(Debug, Clone)]
struct Record<V: CodecFixed<Cfg = ()>> {
    value: V,
    crc: u32,
}

impl<V: CodecFixed<Cfg = ()>> Record<V> {
    /// Serialize `value` followed by the CRC of its serialized bytes.
    fn encode(value: &V) -> Vec<u8> {
        let mut buf = Vec::with_capacity(Self::SIZE);
        value.write(&mut buf);
        assert_eq!(buf.len(), V::SIZE, "write() did not write expected bytes");
        let crc = Crc32::checksum(&buf);
        crc.write(&mut buf);
        buf
    }

    /// Deserialize a record, returning the value only if the stored CRC matches the raw
    /// value bytes.
    fn decode_valid(mut buf: &[u8]) -> Option<V> {
        let crc = Crc32::checksum(buf.get(..V::SIZE)?);
        let record = Self::read(&mut buf).ok()?;
        (record.crc == crc).then_some(record.value)
    }
}

impl<V: CodecFixed<Cfg = ()>> FixedSize for Record<V> {
    const SIZE: usize = V::SIZE + crc32::Digest::SIZE;
}

impl<V: CodecFixed<Cfg = ()>> CodecWrite for Record<V> {
    fn write(&self, buf: &mut impl BufMut) {
        self.value.write(buf);
        self.crc.write(buf);
    }
}

impl<V: CodecFixed<Cfg = ()>> Read for Record<V> {
    type Cfg = ();

    fn read_cfg(buf: &mut impl Buf, _: &Self::Cfg) -> Result<Self, commonware_codec::Error> {
        let value = V::read(buf)?;
        let crc = u32::read(buf)?;

        Ok(Self { value, crc })
    }
}

#[cfg(feature = "arbitrary")]
impl<V: CodecFixed<Cfg = ()>> arbitrary::Arbitrary<'_> for Record<V>
where
    V: for<'a> arbitrary::Arbitrary<'a>,
{
    fn arbitrary(u: &mut arbitrary::Unstructured<'_>) -> arbitrary::Result<Self> {
        let value = V::arbitrary(u)?;
        let mut buf = Vec::with_capacity(V::SIZE);
        value.write(&mut buf);
        let crc = Crc32::checksum(&buf);
        Ok(Self { value, crc })
    }
}

/// A section's blob: open, or closed until a read or a write first opens it.
struct Section<B: Blob> {
    opening: Opening<(B, u64)>,
    blob: OnceLock<Write<B>>,
}

impl<B: Blob> Section<B> {
    fn opened(blob: Write<B>) -> Self {
        Self {
            opening: Opening::closed(),
            blob: OnceLock::from(blob),
        }
    }

    fn closed() -> Self {
        Self {
            opening: Opening::closed(),
            blob: OnceLock::new(),
        }
    }
}

/// The store's state, boxed so the public [Ordinal] handle stays pointer-sized.
struct Inner<E: Context, V: CodecFixed<Cfg = ()>> {
    // Configuration and context
    context: E,
    config: Config,

    // Opens a closed section's blob, owned by the open it starts
    opener: Arc<E>,

    // Index blobs for storing key records
    blobs: BTreeMap<u64, Section<E::Blob>>,

    // RMap for interval tracking
    intervals: RMap,

    // Pending sections to be synced.
    pending: BTreeSet<u64>,

    // Metrics
    puts: Counter,
    gets: Counter,
    has: Counter,
    syncs: Counter,
    pruned: Counter,

    _phantom: PhantomData<V>,
}

impl<E: Context, V: CodecFixed<Cfg = ()>> Inner<E, V> {
    /// See [Ordinal::init].
    async fn init(
        context: E,
        config: Config,
        bits: Option<BTreeMap<u64, &Option<BitMap>>>,
    ) -> Result<Self, Error> {
        // Reset the store unless committed bits are provided to recover from the stored blobs
        let record_size = Record::<V>::SIZE as u64;
        let items_per_blob = config.items_per_blob.get();
        let mut blobs = BTreeMap::new();
        let stored_blobs = if bits.is_none() {
            match context.remove(&config.partition, None).await {
                Ok(()) | Err(RError::PartitionMissing(_)) => Vec::new(),
                Err(err) => return Err(Error::Runtime(err)),
            }
        } else {
            match context.scan(&config.partition).await {
                Ok(blobs) => blobs,
                Err(RError::PartitionMissing(_)) => Vec::new(),
                Err(err) => return Err(Error::Runtime(err)),
            }
        };

        // Open every blob its committed bits do not mark full and check it for partial records:
        // a full section stays closed until a read or a write opens it
        let mut closed = BTreeSet::new();
        for name in stored_blobs {
            let index = match name.as_slice().try_into() {
                Ok(index) => u64::from_be_bytes(index),
                Err(_) => Err(Error::InvalidBlobName(hex(&name)))?,
            };
            let full = bits
                .as_ref()
                .and_then(|bits| bits.get(&index))
                .is_some_and(|bits| bits.is_none());
            if full {
                closed.insert(index);
                continue;
            }
            let (blob, mut len) = context.open(&config.partition, &name).await?;

            // Check if blob size is aligned to record size
            if bits.is_some() && len % record_size != 0 {
                warn!(
                    blob = index,
                    invalid_size = len,
                    record_size,
                    "blob size is not a multiple of record size, truncating"
                );
                len -= len % record_size;
                blob.resize(len).await?;
                blob.sync().await?;
            }

            debug!(blob = index, len, "found index blob");
            blobs.insert(index, (blob, len));
        }

        // Initialize intervals by scanning committed records
        debug!(
            blobs = blobs.len(),
            "rebuilding intervals from existing index"
        );
        let start = context.current();
        let mut items = 0;
        let mut intervals = RMap::new();
        if let Some(bits) = &bits {
            // Drop sections the committed bits do not cover
            let sections = blobs.keys().copied().collect::<Vec<_>>();
            for section in sections {
                let keep = match bits.get(&section) {
                    Some(Some(bits)) => bits.count_ones() != 0,
                    Some(None) => true,
                    None => false,
                };
                if !keep {
                    context
                        .remove(&config.partition, Some(&section.to_be_bytes()))
                        .await?;
                    blobs.remove(&section);
                }
            }

            // Replay ignores records outside the committed bits, but recovery clears them so
            // stored blobs match the checkpointed view
            let empty = vec![0u8; Record::<V>::SIZE];
            for (section, (blob, size)) in &blobs {
                // A section with no bitmap requires every record, so nothing is cleared
                let Some(Some(bits)) = bits.get(section) else {
                    continue;
                };
                let mut modified = false;
                for bit_index in 0..(*size / record_size) {
                    if bit_index >= bits.len() || !bits.get(bit_index) {
                        blob.write_at(
                            bit_index * record_size,
                            empty.clone(),
                            WriteOptions::default(),
                        )
                        .await?;
                        modified = true;
                    }
                }
                if modified {
                    blob.sync().await?;
                }
            }

            // Rebuild intervals from the committed records
            for (section, bits) in bits {
                if let Some(bits) = bits
                    && bits.count_ones() == 0
                {
                    continue;
                }

                if bits.is_none() && closed.contains(section) {
                    let first = section * items_per_blob;
                    intervals.insert_range(first, first + items_per_blob - 1);
                    items += items_per_blob;
                    continue;
                }

                let Some((_, size)) = blobs.get(section) else {
                    return Err(Error::MissingRecord(section * items_per_blob));
                };

                // A section replays every record unless a bitmap restricts replay
                // to the records it marks
                let mut set_indices = bits.as_ref().map(|bits| bits.ones_iter());
                let mut all_indices = 0..items_per_blob;

                // Committed bits are published only once the records they cover are durable,
                // and an unmarked section is one whose every record was committed, so no record
                // is re-read: membership comes from the bits and damage surfaces at get.
                while let Some(bit_index) = set_indices
                    .as_mut()
                    .map_or_else(|| all_indices.next(), |indices| indices.next())
                {
                    let index = section * items_per_blob + bit_index;
                    if bit_index >= items_per_blob {
                        return Err(Error::MissingRecord(index));
                    }
                    let offset = bit_index * record_size;
                    if offset + record_size > *size {
                        return Err(Error::MissingRecord(index));
                    }

                    items += 1;
                    intervals.insert(index);
                }
            }
        }
        debug!(
            items,
            elapsed = ?context.current().duration_since(start).unwrap_or_default(),
            "rebuilt intervals"
        );

        // Wrap blobs in write buffers
        let blobs = blobs
            .into_iter()
            .map(|(index, (blob, len))| {
                let blob = Write::from_pooler(&context, blob, len, config.write_buffer);
                (index, Section::opened(blob))
            })
            .chain(closed.into_iter().map(|index| (index, Section::closed())))
            .collect();

        // Initialize metrics
        let puts = context.counter("puts", "Number of put calls");
        let gets = context.counter("gets", "Number of get calls");
        let has = context.counter("has", "Number of has calls");
        let syncs = context.counter("syncs", "Number of sync calls");
        let pruned = context.counter("pruned", "Number of pruned blobs");

        Ok(Self {
            opener: Arc::new(context.child("opener")),
            context,
            config,
            blobs,
            intervals,
            pending: BTreeSet::new(),
            puts,
            gets,
            has,
            syncs,
            pruned,
            _phantom: PhantomData,
        })
    }

    /// See [Ordinal::put].
    async fn put(&mut self, index: u64, value: V) -> Result<(), Error> {
        self.puts.inc();

        // Check if blob exists
        let items_per_blob = self.config.items_per_blob.get();
        let section = index / items_per_blob;
        let slot = self.blobs.entry(section).or_insert_with(Section::closed);
        if slot.blob.get().is_none() {
            let (blob, len) = self
                .context
                .open(&self.config.partition, &section.to_be_bytes())
                .await?;
            let _ = slot.blob.set(Write::from_pooler(
                &self.context,
                blob,
                len,
                self.config.write_buffer,
            ));
            debug!(section, "opened blob");
        }

        // Write the value to the blob
        let blob = slot.blob.get_mut().expect("the section's blob is open");
        let offset = (index % items_per_blob) * Record::<V>::SIZE as u64;
        blob.write_at(offset, Record::encode(&value)).await?;
        self.pending.insert(section);

        // Add to intervals
        self.intervals.insert(index);

        Ok(())
    }

    /// See [Ordinal::get].
    async fn get(&self, index: u64) -> Result<Option<V>, Error> {
        self.gets.inc();

        // If get isn't in an interval, it doesn't exist and we don't need to access disk
        if self.intervals.get(&index).is_none() {
            return Ok(None);
        }

        // Read from disk
        let items_per_blob = self.config.items_per_blob.get();
        let section = index / items_per_blob;
        let blob = self.open(section).await?;
        let offset = (index % items_per_blob) * Record::<V>::SIZE as u64;
        let read_buf = blob.read_at(offset, Record::<V>::SIZE).await?.coalesce();

        // If record is valid, return it
        let value =
            Record::<V>::decode_valid(read_buf.as_ref()).ok_or(Error::InvalidRecord(index))?;
        Ok(Some(value))
    }

    /// The section's blob, opened once by its first reader when it is closed.
    async fn open(&self, section: u64) -> Result<&Write<E::Blob>, Error> {
        let slot = self
            .blobs
            .get(&section)
            .expect("an indexed record's section is held");
        if let Some(blob) = slot.blob.get() {
            return Ok(blob);
        }
        let (blob, len) = slot
            .opening
            .open(|| {
                let opener = self.opener.clone();
                let partition = self.config.partition.clone();
                async move { opener.open(&partition, &section.to_be_bytes()).await }.boxed()
            })
            .await?;
        Ok(slot
            .blob
            .get_or_init(|| Write::from_pooler(&self.context, blob, len, self.config.write_buffer)))
    }

    /// See [Ordinal::has].
    fn has(&self, index: u64) -> bool {
        self.has.inc();

        self.intervals.get(&index).is_some()
    }

    /// See [Ordinal::next_gap].
    fn next_gap(&self, index: u64) -> (Option<u64>, Option<u64>) {
        self.intervals.next_gap(index)
    }

    /// See [Ordinal::ranges].
    fn ranges(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.intervals.iter().map(|(&s, &e)| (s, e))
    }

    /// See [Ordinal::ranges_from].
    fn ranges_from(&self, from: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.intervals.iter_from(from).map(|(&s, &e)| (s, e))
    }

    /// See [Ordinal::first_index].
    fn first_index(&self) -> Option<u64> {
        self.intervals.first_index()
    }

    /// See [Ordinal::last_index].
    fn last_index(&self) -> Option<u64> {
        self.intervals.last_index()
    }

    /// See [Ordinal::missing_items].
    fn missing_items(&self, start: u64, max: usize) -> Vec<u64> {
        self.intervals.missing_items(start, max)
    }

    /// See [Ordinal::prune].
    async fn prune(&mut self, min: u64) -> Result<(), Error> {
        // Collect sections to remove
        let items_per_blob = self.config.items_per_blob.get();
        let min_section = min / items_per_blob;
        let sections_to_remove: Vec<u64> = self
            .blobs
            .keys()
            .filter(|&&section| section < min_section)
            .copied()
            .collect();

        // Remove the collected sections
        for section in sections_to_remove {
            if let Some(blob) = self.blobs.remove(&section) {
                drop(blob);
                self.context
                    .remove(&self.config.partition, Some(&section.to_be_bytes()))
                    .await?;

                // Remove the corresponding index range from intervals
                let start_index = section * items_per_blob;
                let end_index = (section + 1) * items_per_blob - 1;
                self.intervals.remove(start_index, end_index);
                debug!(section, start_index, end_index, "pruned blob");
            }

            // Update metrics
            self.pruned.inc();
        }

        // Clean pending entries that fall into pruned sections.
        self.pending.retain(|&section| section >= min_section);

        Ok(())
    }

    /// See [Ordinal::sync].
    async fn sync(&mut self) -> Result<(), Error> {
        self.syncs.inc();

        if self.pending.is_empty() {
            return Ok(());
        }

        let futures: Vec<_> = self
            .blobs
            .iter_mut()
            .filter(|(section, _)| self.pending.contains(section))
            .filter_map(|(_, slot)| slot.blob.get_mut())
            .map(|blob| blob.sync())
            .collect();
        try_join_all(futures).await?;

        // Clear pending sections.
        self.pending.clear();

        Ok(())
    }

    /// See [Ordinal::destroy].
    async fn destroy(self) -> Result<(), Error> {
        for (i, blob) in self.blobs.into_iter() {
            drop(blob);
            self.context
                .remove(&self.config.partition, Some(&i.to_be_bytes()))
                .await?;
            debug!(section = i, "destroyed blob");
        }
        match self.context.remove(&self.config.partition, None).await {
            Ok(()) => {}
            Err(RError::PartitionMissing(_)) => {
                // Partition already removed or never existed.
            }
            Err(err) => return Err(Error::Runtime(err)),
        }
        Ok(())
    }
}

/// Implementation of [Ordinal].
///
/// Mutating functions consume the store and return it only on success: an error (or a dropped
/// future) destroys the handle.
pub struct Ordinal<E: Context, V: CodecFixed<Cfg = ()>>(Box<Inner<E, V>>);

impl<E: Context, V: CodecFixed<Cfg = ()>> std::fmt::Debug for Ordinal<E, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ordinal")
            .field("first_index", &self.0.intervals.first_index())
            .field("last_index", &self.0.intervals.last_index())
            .finish_non_exhaustive()
    }
}

impl<E: Context, V: CodecFixed<Cfg = ()>> Ordinal<E, V> {
    /// Initialize a new [Ordinal] instance with a collection of [BitMap]s (indicating which
    /// records should be considered available).
    ///
    /// If a section is not provided in the [BTreeMap], all records in that section are considered
    /// unavailable. If a [BitMap] is provided for a section, all records in that section are
    /// considered available if and only if the [BitMap] is set for the record. If a section is provided
    /// but no [BitMap] is populated, all records in that section are considered available.
    ///
    /// Passing `Some(BTreeMap::new())` or `None` removes all stored sections and starts empty.
    pub async fn init(
        context: E,
        config: Config,
        bits: Option<BTreeMap<u64, &Option<BitMap>>>,
    ) -> Result<Self, Error> {
        Ok(Self(Box::new(Inner::init(context, config, bits).await?)))
    }

    /// Add a value at the specified index (pending until sync).
    pub async fn put(mut self, index: u64, value: V) -> Result<Self, Error> {
        self.0.put(index, value).await?;
        Ok(self)
    }

    /// Get the value for a given index.
    pub async fn get(&self, index: u64) -> Result<Option<V>, Error> {
        self.0.get(index).await
    }

    /// Check if an index exists.
    pub fn has(&self, index: u64) -> bool {
        self.0.has(index)
    }

    /// Get the next gap information for backfill operations.
    pub fn next_gap(&self, index: u64) -> (Option<u64>, Option<u64>) {
        self.0.next_gap(index)
    }

    /// Get an iterator over all ranges in the [Ordinal].
    pub fn ranges(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.0.ranges()
    }

    /// Get an iterator over ranges that overlap or follow `from`.
    pub fn ranges_from(&self, from: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.0.ranges_from(from)
    }

    /// Retrieve the first index in the [Ordinal].
    pub fn first_index(&self) -> Option<u64> {
        self.0.first_index()
    }

    /// Retrieve the last index in the [Ordinal].
    pub fn last_index(&self) -> Option<u64> {
        self.0.last_index()
    }

    /// Returns up to `max` missing items starting from `start`.
    ///
    /// This method iterates through gaps between existing ranges, collecting missing indices
    /// until either `max` items are found or there are no more gaps to fill.
    pub fn missing_items(&self, start: u64, max: usize) -> Vec<u64> {
        self.0.missing_items(start, max)
    }

    /// Prune indices older than `min` by removing entire blobs.
    ///
    /// Pruning is done at blob boundaries to avoid partial deletions. A blob is pruned only if
    /// all possible indices in that blob are less than `min`.
    pub async fn prune(mut self, min: u64) -> Result<Self, Error> {
        self.0.prune(min).await?;
        Ok(self)
    }

    /// Write all pending entries and sync all modified [Blob]s.
    pub async fn sync(mut self) -> Result<Self, Error> {
        self.0.sync().await?;
        Ok(self)
    }

    /// Destroy [Ordinal] and remove all data.
    pub async fn destroy(self) -> Result<(), Error> {
        self.0.destroy().await
    }
}

#[cfg(all(test, feature = "arbitrary"))]
mod conformance {
    use super::*;
    use commonware_codec::conformance::CodecConformance;

    commonware_conformance::conformance_tests! {
        CodecConformance<Record<u32>>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use commonware_runtime::deterministic::Context;

    type TestOrdinal = Ordinal<Context, u64>;

    fn is_send<T: Send>(_: T) {}

    #[allow(dead_code)]
    fn assert_ordinal_futures_are_send(ordinal: TestOrdinal, key: u64) {
        is_send(ordinal.get(key));
        is_send(ordinal.put(key, 0u64));
    }

    #[allow(dead_code)]
    fn assert_ordinal_destroy_is_send(ordinal: TestOrdinal) {
        is_send(ordinal.destroy());
    }
}
