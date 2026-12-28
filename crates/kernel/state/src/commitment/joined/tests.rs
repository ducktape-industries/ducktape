use std::sync::{Arc, Mutex};

use commonware_runtime::{Runner as _, deterministic};
use futures::TryStreamExt as _;

use super::*;

fn joined<B>(blob: B) -> Joined<B> {
    Joined {
        blob,
        file: PathBuf::new(),
        touches: Touches::default(),
        new_files: NewFiles::SureAtOnce,
    }
}

struct Asked<B> {
    blob: B,
    ranges: Arc<Mutex<Vec<(u64, usize)>>>,
}

impl<B: Blob> Blob for Asked<B> {
    fn read_at_buf(
        &self,
        offset: u64,
        len: usize,
        bufs: impl Into<IoBufsMut> + Send,
        options: ReadOptions,
    ) -> impl Future<Output = Result<IoBufsMut, Error>> + Send {
        self.blob.read_at_buf(offset, len, bufs, options)
    }

    fn read_at(
        &self,
        offset: u64,
        len: usize,
        options: ReadOptions,
    ) -> impl Future<Output = Result<IoBufsMut, Error>> + Send {
        self.blob.read_at(offset, len, options)
    }

    fn read_many(
        &self,
        ranges: &[(u64, usize)],
        options: ReadOptions,
    ) -> impl Stream<Item = Result<(usize, IoBufsMut), Error>> + Send {
        self.ranges.lock().unwrap().extend(ranges);
        self.blob.read_many(ranges, options)
    }

    fn write_at(
        &self,
        offset: u64,
        bufs: impl Into<IoBufs> + Send,
        options: WriteOptions,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        self.blob.write_at(offset, bufs, options)
    }

    fn resize(&self, len: u64) -> impl Future<Output = Result<(), Error>> + Send {
        self.blob.resize(len)
    }

    fn sync(&self) -> impl Future<Output = Result<(), Error>> + Send {
        self.blob.sync()
    }

    fn start_sync(&self) -> impl Future<Output = Handle<()>> + Send {
        self.blob.start_sync()
    }
}

#[test]
fn ranges_end_to_end_are_one_read_and_each_gets_its_own_bytes() {
    deterministic::Runner::default().start(|context| async move {
        let (blob, _) = context.open("rows", b"row").await.unwrap();
        let bytes: Vec<u8> = (0..=255).collect();
        blob.write_at(0, bytes.clone(), WriteOptions::default())
            .await
            .unwrap();
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let joined = joined(Asked {
            blob,
            ranges: ranges.clone(),
        });
        let asked = [(0, 10), (10, 30), (40, 2), (100, 5), (104, 6), (110, 1)];
        let mut read: Vec<(usize, IoBufsMut)> = joined
            .read_many(&asked, ReadOptions::default())
            .try_collect()
            .await
            .unwrap();
        read.sort_by_key(|(index, _)| *index);
        assert_eq!(
            *ranges.lock().unwrap(),
            [(0, 42), (100, 5), (104, 7)],
            "only ranges that lie end to end are joined"
        );
        assert_eq!(read.len(), asked.len());
        for ((index, got), (at, (offset, len))) in read.into_iter().zip(asked.iter().enumerate()) {
            let start = *offset as usize;
            assert_eq!(index, at);
            assert_eq!(got.coalesce().as_ref(), &bytes[start..start + len]);
        }
    });
}

#[test]
fn a_range_past_the_end_fails_the_whole_read() {
    deterministic::Runner::default().start(|context| async move {
        let (blob, _) = context.open("rows", b"row").await.unwrap();
        blob.write_at(0, vec![1; 8], WriteOptions::default())
            .await
            .unwrap();
        let joined = joined(blob);
        let read: Result<Vec<(usize, IoBufsMut)>, Error> = joined
            .read_many(&[(0, 8), (8, 8)], ReadOptions::default())
            .try_collect()
            .await;
        assert!(read.is_err());
    });
}
