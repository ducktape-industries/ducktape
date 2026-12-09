//! A commitment's snapshot index, kept beside its log when its store closes and read back once by
//! the next open, which deletes it before the db opens.
use commonware_codec::DecodeExt as _;
use commonware_cryptography::sha256::Digest;
use commonware_runtime::{Blob as _, ReadOptions, WriteOptions};
use commonware_storage::{
    Context, index::unordered::Index, merkle::Location, qmdb::any::Kept, translator::EightCap,
};
use sha2::Digest as _;

use super::{Db, Family, partition_prefix};

type Result<T> = std::result::Result<T, commonware_storage::qmdb::Error<Family>>;

const NAME: &[u8] = b"index";
const LAYOUT: u32 = 1;
const HEADER: usize = 8 + 8 + 32 + 8;
const SUM: usize = 32;

fn tag() -> Vec<u8> {
    format!(
        "kept index {LAYOUT} {}\n",
        std::any::type_name::<EightCap>()
    )
    .into_bytes()
}

pub(super) struct Taken {
    pub(super) kept: Kept<Family, Digest>,
    pub(super) chains: Chains,
}

pub(super) struct Chains {
    chains: u64,
    bytes: Vec<u8>,
    from: usize,
}

impl Chains {
    pub(super) fn fill(self, index: &mut Index<EightCap, Location<Family>>) {
        index.reserve(usize::try_from(self.chains).unwrap_or(usize::MAX));
        let mut at = &self.bytes[self.from..];
        while !at.is_empty() {
            let key = u64_at(&mut at);
            let overflow = u32_at(&mut at);
            let head = Location::new(u64_at(&mut at));
            let overflow = (0..overflow)
                .map(|_| Location::new(u64_at(&mut at)))
                .collect();
            index.restore(key, head, overflow);
        }
    }
}

fn partition(name: &str) -> String {
    format!("{}kept", partition_prefix(name))
}

pub(super) async fn keep<E: Context>(context: &E, name: &str, db: &Db<E>) -> Result<()> {
    let index = db.snapshot();
    let mut bytes = tag();
    let header = bytes.len();
    let mut chains = 0u64;
    bytes.extend_from_slice(&(*db.bounds().end).to_le_bytes());
    bytes.extend_from_slice(&(*db.sync_boundary()).to_le_bytes());
    bytes.extend_from_slice(db.root().as_ref());
    bytes.extend_from_slice(&0u64.to_le_bytes());
    for (key, head, overflow) in index.chains() {
        chains += 1;
        let count = u32::try_from(overflow.len()).expect("a translated key's chain fits a u32");
        bytes.extend_from_slice(&key.to_le_bytes());
        bytes.extend_from_slice(&count.to_le_bytes());
        bytes.extend_from_slice(&(**head).to_le_bytes());
        for location in overflow {
            bytes.extend_from_slice(&(**location).to_le_bytes());
        }
    }
    bytes[header + HEADER - 8..header + HEADER].copy_from_slice(&chains.to_le_bytes());
    let sum = sha2::Sha256::digest(&bytes);
    bytes.extend_from_slice(&sum);
    let len = bytes.len() as u64;
    let (blob, _) = context.open(&partition(name), NAME).await?;
    blob.write_at(0, bytes, WriteOptions::DONT_CACHE).await?;
    blob.resize(len).await?;
    blob.sync().await?;
    Ok(())
}

pub(super) async fn take<E: Context>(context: &E, name: &str) -> Result<Option<Taken>> {
    let partition = partition(name);
    let (blob, len) = context.open(&partition, NAME).await?;
    let bytes = match usize::try_from(len) {
        Ok(len) if len >= tag().len() + HEADER + SUM => Some(
            blob.read_at(0, len, ReadOptions::DONT_CACHE)
                .await?
                .coalesce()
                .as_ref()
                .to_vec(),
        ),
        _ => None,
    };
    drop(blob);
    context.remove(&partition, None).await?;
    Ok(bytes.and_then(taken))
}

fn taken(mut bytes: Vec<u8>) -> Option<Taken> {
    let (kept, sum) = bytes.split_at(bytes.len() - SUM);
    let whole = sha2::Sha256::digest(kept).as_slice() == sum;
    if !whole {
        return None;
    }
    bytes.truncate(bytes.len() - SUM);
    let tag = tag();
    if !bytes.starts_with(&tag) {
        return None;
    }
    let mut at = &bytes[tag.len()..];
    let size = u64_at(&mut at);
    let floor = Location::new(u64_at(&mut at));
    let root = Digest::decode(&at[..32]).ok()?;
    at = &at[32..];
    let chains = u64_at(&mut at);
    let from = tag.len() + HEADER;
    Some(Taken {
        kept: Kept { size, floor, root },
        chains: Chains {
            chains,
            bytes,
            from,
        },
    })
}

fn u64_at(at: &mut &[u8]) -> u64 {
    let (head, rest) = at.split_at(8);
    *at = rest;
    u64::from_le_bytes(head.try_into().expect("eight bytes"))
}

fn u32_at(at: &mut &[u8]) -> u32 {
    let (head, rest) = at.split_at(4);
    *at = rest;
    u32::from_le_bytes(head.try_into().expect("four bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(tag: &[u8]) -> Vec<u8> {
        let mut bytes = tag.to_vec();
        bytes.extend_from_slice(&7u64.to_le_bytes());
        bytes.extend_from_slice(&3u64.to_le_bytes());
        bytes.extend_from_slice(&[9u8; 32]);
        bytes.extend_from_slice(&0u64.to_le_bytes());
        let sum = sha2::Sha256::digest(&bytes);
        bytes.extend_from_slice(&sum);
        bytes
    }

    #[test]
    fn a_kept_index_is_taken_only_under_this_builds_layout_and_translator() {
        assert!(taken(file(&tag())).is_some());
        let ours = String::from_utf8(tag()).unwrap();
        let older = ours.replace(&format!("index {LAYOUT} "), "index 0 ");
        let other = ours.replace("EightCap", "FourCap");
        assert_ne!(older, ours);
        assert_ne!(other, ours);
        assert!(taken(file(older.as_bytes())).is_none());
        assert!(taken(file(other.as_bytes())).is_none());
    }
}
