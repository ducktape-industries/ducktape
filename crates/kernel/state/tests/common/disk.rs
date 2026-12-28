//! A disk that knows which of its bytes and names are sure. It counts the syncs it is asked for and
//! ends one that was only begun when somebody waits for it. A file that is closed keeps nothing no
//! sync covers, as the runtime's contract allows. The disk stops where a test says, and leaves of
//! what was not sure whatever a power cut may leave.
use std::collections::BTreeMap;
use std::future::Future;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, MutexGuard};

use commonware_runtime::{
    Blob, BlobVersion, Error, Handle, IoBufMut, IoBufs, IoBufsMut, ReadOptions, Storage,
    WriteOptions,
};

use crate::over::Over;

/// What a power cut leaves of the bytes and names no sync covered.
#[derive(Clone, Copy, Debug)]
pub enum Cut {
    Nothing,
    Names,
    EveryOtherFile,
    Zeros,
}

pub const CUTS: [Cut; 4] = [Cut::Nothing, Cut::Names, Cut::EveryOtherFile, Cut::Zeros];

#[derive(Clone, Default)]
pub struct Disk(Arc<Mutex<Held>>);

#[derive(Default)]
struct Held {
    folders: BTreeMap<String, BTreeMap<Vec<u8>, File>>,
    steps: usize,
    stops_at: Option<usize>,
    syncs: usize,
    waits: usize,
    unsure_names: usize,
}

struct File {
    bytes: Arc<Mutex<Bytes>>,
    is_name_sure: bool,
}

#[derive(Default)]
struct Bytes {
    now: Vec<u8>,
    /// What the last sync begun covers, until somebody waits for it.
    begun: Option<Vec<u8>>,
    sure: Option<Vec<u8>>,
    is_torn: bool,
}

impl Bytes {
    fn is_covered(&self) -> bool {
        self.begun.as_ref().or(self.sure.as_ref()) == Some(&self.now)
    }

    fn after(&self, cut: Cut, is_whole: bool) -> Bytes {
        let zeros = matches!(cut, Cut::Zeros);
        let mut now = match (is_whole, &self.sure) {
            (true, _) => self.now.clone(),
            (false, Some(sure)) => sure.clone(),
            (false, None) => Vec::new(),
        };
        if zeros {
            now.resize(now.len().max(self.now.len()), 0);
        }
        let has_header = is_whole || self.sure.is_some();
        Bytes {
            is_torn: zeros && !has_header,
            begun: None,
            sure: has_header.then(|| now.clone()),
            now,
        }
    }
}

impl Held {
    fn has_stopped(&self) -> bool {
        self.stops_at == Some(self.steps)
    }

    fn step(&mut self) -> Result<(), Error> {
        if self.has_stopped() {
            return Err(Error::Closed);
        }
        self.steps += 1;
        Ok(())
    }

    fn begin(&mut self, bytes: &Mutex<Bytes>) -> Result<(), Error> {
        self.step()?;
        let mut bytes = bytes.lock().unwrap();
        if !bytes.is_covered() {
            self.syncs += 1;
            bytes.begun = Some(bytes.now.clone());
        }
        Ok(())
    }

    fn end(&mut self, bytes: &Mutex<Bytes>) -> Result<(), Error> {
        self.step()?;
        let mut bytes = bytes.lock().unwrap();
        if let Some(begun) = bytes.begun.take() {
            self.waits += 1;
            bytes.sure = Some(begun);
        }
        Ok(())
    }

    fn sync(&mut self, bytes: &Mutex<Bytes>) -> Result<(), Error> {
        self.begin(bytes)?;
        self.end(bytes)
    }

    fn sync_names(&mut self, partition: &str) -> Result<(), Error> {
        self.step()?;
        let files = self.folders.get_mut(partition).into_iter().flatten();
        let mut unsure = files.filter(|(_, file)| !file.is_name_sure).peekable();
        let is_owed = unsure.peek().is_some();
        self.syncs += usize::from(is_owed);
        self.waits += usize::from(is_owed);
        unsure.for_each(|(_, file)| file.is_name_sure = true);
        Ok(())
    }
}

impl Disk {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap()
    }

    pub fn steps(&self) -> usize {
        self.held().steps
    }

    pub fn stop_at(&self, step: usize) {
        self.held().stops_at = Some(step);
    }

    pub fn syncs(&self) -> usize {
        self.held().syncs
    }

    pub fn waits(&self) -> usize {
        self.held().waits
    }

    pub fn syncs_under_way(&self) -> usize {
        let held = self.held();
        let files = held.folders.values().flat_map(BTreeMap::values);
        let under_way = files.filter(|file| file.bytes.lock().unwrap().begun.is_some());
        under_way.count()
    }

    pub fn unsure_names(&self) -> usize {
        self.held().unsure_names
    }

    pub fn files(&self) -> usize {
        self.held().folders.values().map(BTreeMap::len).sum()
    }

    pub fn cut(&self, cut: Cut) {
        let mut held = self.held();
        held.stops_at = None;
        let mut index = 0;
        for files in held.folders.values_mut() {
            files.retain(|_, file| {
                index += 1;
                let is_whole = matches!(cut, Cut::EveryOtherFile) && index % 2 == 0;
                let is_gone = matches!(cut, Cut::Nothing) && !file.is_name_sure;
                let left = file.bytes.lock().unwrap().after(cut, is_whole);
                *file = File {
                    bytes: Arc::new(Mutex::new(left)),
                    is_name_sure: true,
                };
                !is_gone
            });
        }
    }

    pub fn laid_onto(&self, other: &Disk, named: impl Fn(&str) -> Option<String>) {
        let held = self.held();
        let laid = held.folders.iter().filter_map(|(partition, files)| {
            let files = files.iter().map(|(name, file)| {
                let now = file.bytes.lock().unwrap().now.clone();
                let bytes = Bytes {
                    begun: None,
                    sure: Some(now.clone()),
                    now,
                    is_torn: false,
                };
                let file = File {
                    bytes: Arc::new(Mutex::new(bytes)),
                    is_name_sure: true,
                };
                (name.clone(), file)
            });
            Some((named(partition)?, files.collect::<BTreeMap<_, _>>()))
        });
        other.held().folders.extend(laid);
    }

    fn open(&self, partition: &str, name: &[u8], creates_sure: bool) -> Result<(Laid, u64), Error> {
        let mut held = self.held();
        let files = held.folders.entry(partition.to_owned()).or_default();
        let found = files.get(name).map(|file| file.bytes.clone());
        let bytes = found.unwrap_or_default();
        let (folder, file) = (partition.to_owned(), String::from_utf8_lossy(name).into());
        let is_held = Arc::strong_count(&bytes) > 2;
        if is_held {
            return Err(Error::BlobAlreadyOpen(folder, file));
        }
        let (is_new, is_torn) = {
            let bytes = bytes.lock().unwrap();
            (bytes.now.is_empty() && bytes.sure.is_none(), bytes.is_torn)
        };
        if is_torn {
            let reason = "its header is torn".to_owned();
            return Err(Error::BlobCorrupt(folder, file, reason));
        }
        let file = File {
            bytes: bytes.clone(),
            is_name_sure: files.get(name).is_some_and(|file| file.is_name_sure),
        };
        files.insert(name.to_owned(), file);
        let is_owed = is_new && !creates_sure;
        if is_owed {
            held.step()?;
            held.unsure_names += 1;
        } else {
            held.sync(&bytes)?;
            held.sync_names(partition)?;
        }
        let len = bytes.lock().unwrap().now.len() as u64;
        let disk = self.clone();
        Ok((Laid { disk, bytes }, len))
    }
}

/// An open file of the disk.
pub struct Laid {
    disk: Disk,
    bytes: Arc<Mutex<Bytes>>,
}

impl Drop for Laid {
    fn drop(&mut self) {
        if self.disk.held().has_stopped() {
            return;
        }
        let mut bytes = self.bytes.lock().unwrap();
        if !bytes.is_covered() {
            let covered = bytes.begun.as_ref().or(bytes.sure.as_ref());
            bytes.now = covered.cloned().unwrap_or_default();
        }
    }
}

impl Blob for Laid {
    fn read_at_buf(
        &self,
        offset: u64,
        len: usize,
        _bufs: impl Into<IoBufsMut> + Send,
        options: ReadOptions,
    ) -> impl Future<Output = Result<IoBufsMut, Error>> + Send {
        self.read_at(offset, len, options)
    }

    async fn read_at(
        &self,
        offset: u64,
        len: usize,
        _options: ReadOptions,
    ) -> Result<IoBufsMut, Error> {
        let bytes = self.bytes.lock().unwrap();
        let from = offset as usize;
        let read = bytes.now.get(from..from + len);
        let read = read.ok_or(Error::BlobInsufficientLength)?;
        Ok(IoBufMut::from(read).into())
    }

    async fn write_at(
        &self,
        offset: u64,
        bufs: impl Into<IoBufs> + Send,
        options: WriteOptions,
    ) -> Result<(), Error> {
        let written = bufs.into().coalesce();
        let (from, end) = (offset as usize, offset as usize + written.len());
        let mut held = self.disk.held();
        held.step()?;
        {
            let mut bytes = self.bytes.lock().unwrap();
            let len = bytes.now.len().max(end);
            bytes.now.resize(len, 0);
            bytes.now[from..end].copy_from_slice(written.as_ref());
        }
        match options.contains(WriteOptions::SYNC) {
            true => held.sync(&self.bytes),
            false => Ok(()),
        }
    }

    async fn resize(&self, len: u64) -> Result<(), Error> {
        self.disk.held().step()?;
        self.bytes.lock().unwrap().now.resize(len as usize, 0);
        Ok(())
    }

    async fn sync(&self) -> Result<(), Error> {
        self.disk.held().sync(&self.bytes)
    }

    async fn start_sync(&self) -> Handle<()> {
        if let Err(error) = self.disk.held().begin(&self.bytes) {
            return Handle::ready(Err(error));
        }
        let (disk, bytes) = (self.disk.clone(), Arc::downgrade(&self.bytes));
        Handle::from_future(async move {
            let bytes = bytes.upgrade();
            bytes.map_or(Ok(()), |bytes| disk.held().end(&bytes))
        })
    }
}

impl<E: Send + Sync + 'static> Storage for Over<E, Disk> {
    type Blob = Laid;

    async fn open_versioned(
        &self,
        partition: &str,
        name: &[u8],
        versions: RangeInclusive<BlobVersion>,
    ) -> Result<(Laid, u64, BlobVersion), Error> {
        let (laid, len) = self.disk.open(partition, name, true)?;
        Ok((laid, len, *versions.end()))
    }

    async fn open_unsynced(
        &self,
        partition: &str,
        name: &[u8],
        versions: RangeInclusive<BlobVersion>,
    ) -> Result<(Laid, u64, BlobVersion), Error> {
        let (laid, len) = self.disk.open(partition, name, false)?;
        Ok((laid, len, *versions.end()))
    }

    async fn remove(&self, partition: &str, name: Option<&[u8]>) -> Result<(), Error> {
        if let Some(name) = name {
            return self.remove_many(partition, &[name.to_owned()]).await;
        }
        let mut held = self.disk.held();
        held.step()?;
        let removed = held.folders.remove(partition);
        removed.ok_or_else(|| Error::PartitionMissing(partition.to_owned()))?;
        Ok(())
    }

    async fn remove_many(&self, partition: &str, names: &[Vec<u8>]) -> Result<(), Error> {
        let mut held = self.disk.held();
        held.step()?;
        let files = held.folders.get_mut(partition);
        let files = files.ok_or_else(|| Error::PartitionMissing(partition.to_owned()))?;
        for name in names {
            let missing = || {
                let name = String::from_utf8_lossy(name).into_owned();
                Error::BlobMissing(partition.to_owned(), name)
            };
            files.remove(name).ok_or_else(missing)?;
        }
        Ok(())
    }

    async fn scan(&self, partition: &str) -> Result<Vec<Vec<u8>>, Error> {
        let mut held = self.disk.held();
        let files = held.folders.get(partition);
        let files = files.ok_or_else(|| Error::PartitionMissing(partition.to_owned()))?;
        let names = files.keys().cloned().collect();
        held.sync_names(partition)?;
        Ok(names)
    }
}
