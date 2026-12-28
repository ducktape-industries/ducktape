// A kept snapshot as one answer: its head (its manifest with its tip's anchor), then each file under
// its runtime in path order as a header and its bytes, then an empty frame. A download writes those a
// join takes in, whatever else it is sent, and resumes from the last one it holds, at that file's length.

use std::cmp::Ordering;
use std::io;
use std::path::{Component, Path, PathBuf};

use abi::{Refusal, reason};
use bytes::{Bytes, BytesMut};
use futures::future::ready;
use futures::stream::BoxStream;
use futures::{Stream, StreamExt as _};
use statesync::{Head, Manifest};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};
use tokio_util::io::ReaderStream;

use super::{Held, MANIFEST, RUNTIME};
use crate::turns::Asker;
use crate::wire::snapshot::{Ask, Part, Resume};
use crate::{Error, Result};

const END: [u8; 4] = 0u32.to_le_bytes();

/// Which of its files a snapshot's answer holds.
#[derive(Clone, Copy)]
pub(crate) enum Parts {
    Every,
    /// Those a join takes in: each log, and no tree over one.
    Logs,
    /// Those a join takes in that reads packs.
    LogsAndPacks,
}

impl Parts {
    pub(crate) fn asked(query: Option<&str>) -> Parts {
        let [logs, packs] = ["logs", "packs"].map(|word| crate::server::asked(query, word));
        match (logs, packs) {
            (true, true) => Parts::LogsAndPacks,
            (true, false) => Parts::Logs,
            (false, _) => Parts::Every,
        }
    }
}

struct Listed {
    name: String,
    path: PathBuf,
    len: u64,
}

pub(crate) async fn served(
    held: Held,
    ask: Ask,
    parts: Parts,
    asker: Asker,
) -> Result<Option<impl Stream<Item = io::Result<Bytes>> + Send + 'static>> {
    let kept = &held.kept;
    let head = Bytes::from(framed(&abi::encode(&kept.head)));
    let runtime = kept.dir.join(RUNTIME);
    let mut listed = asker.offload(move || walked(&runtime)).await??;
    let reads_packs = matches!(parts, Parts::LogsAndPacks);
    let leaves_some_unread = !reads_packs && listed.iter().any(is_pack);
    if leaves_some_unread {
        return Ok(None);
    }
    if let Parts::Logs | Parts::LogsAndPacks = parts {
        listed.retain(|file| is_taken_in(&file.name));
    }
    let parts = futures::stream::iter(sent(listed, &ask, kept.height)).flat_map(part);
    let pieces = futures::stream::once(ready(Ok(head)))
        .chain(parts)
        .chain(futures::stream::once(ready(Ok(Bytes::from_static(&END)))))
        .boxed();
    let answer = Answer {
        pieces,
        _held: held,
    };
    Ok(Some(futures::stream::unfold(answer, next_piece)))
}

struct Answer {
    pieces: BoxStream<'static, io::Result<Bytes>>,
    _held: Held,
}

async fn next_piece(mut answer: Answer) -> Option<(io::Result<Bytes>, Answer)> {
    let piece = answer.pieces.next().await?;
    Some((piece, answer))
}

fn is_taken_in(path: &str) -> bool {
    let partition = path.split('/').next();
    partition.and_then(state::copy_of).is_some()
}

fn is_pack(file: &Listed) -> bool {
    let partition = file.name.split('/').next();
    partition.is_some_and(state::holds_packs)
}

fn sent(listed: Vec<Listed>, ask: &Ask, height: u64) -> Vec<(Listed, u64)> {
    let resume = ask.resume.as_ref();
    let resume = resume.filter(|resume| resume.height == height);
    let left = listed.into_iter().filter_map(|file| from(file, resume));
    left.collect()
}

fn from(file: Listed, resume: Option<&Resume>) -> Option<(Listed, u64)> {
    let Some(resume) = resume else {
        return Some((file, 0));
    };
    match file.name.as_str().cmp(resume.path.as_str()) {
        Ordering::Less => None,
        Ordering::Equal => {
            let within = resume.offset <= file.len;
            let from = match within {
                true => resume.offset,
                false => 0,
            };
            Some((file, from))
        }
        Ordering::Greater => Some((file, 0)),
    }
}

fn part((file, from): (Listed, u64)) -> impl Stream<Item = io::Result<Bytes>> + Send {
    let Listed { name, path, len } = file;
    let header = Bytes::from(framed(&abi::encode(&Part {
        path: name,
        len,
        from,
    })));
    let bytes = futures::stream::once(opened(path, from, len)).flat_map(|opened| match opened {
        Ok(reading) => futures::stream::unfold(Some(reading), read).left_stream(),
        Err(error) => futures::stream::once(ready(Err(error))).right_stream(),
    });
    futures::stream::once(ready(Ok(header))).chain(bytes)
}

struct Reading {
    read: ReaderStream<tokio::io::Take<tokio::fs::File>>,
    left: u64,
}

async fn opened(path: PathBuf, from: u64, len: u64) -> io::Result<Reading> {
    let mut file = tokio::fs::File::open(&path).await?;
    file.seek(io::SeekFrom::Start(from)).await?;
    let left = len - from;
    Ok(Reading {
        read: ReaderStream::with_capacity(file.take(left), blob::PIECE_BYTES as usize),
        left,
    })
}

async fn read(reading: Option<Reading>) -> Option<(io::Result<Bytes>, Option<Reading>)> {
    let mut reading = reading?;
    match reading.read.next().await {
        Some(Ok(bytes)) => {
            reading.left = reading.left.saturating_sub(bytes.len() as u64);
            Some((Ok(bytes), Some(reading)))
        }
        Some(Err(error)) => Some((Err(error), None)),
        None if reading.left == 0 => None,
        None => {
            let short = io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "a snapshot file ended before the length it was listed at",
            );
            Some((Err(short), None))
        }
    }
}

fn framed(bytes: &[u8]) -> Vec<u8> {
    let mut framed = (bytes.len() as u32).to_le_bytes().to_vec();
    framed.extend_from_slice(bytes);
    framed
}

fn walked(root: &Path) -> io::Result<Vec<Listed>> {
    let mut listed = Vec::new();
    walk(root, "", &mut listed)?;
    listed.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(listed)
}

fn walk(dir: &Path, above: &str, listed: &mut Vec<Listed>) -> io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let Some(file_name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is no UTF-8 name", entry.path().display()),
            ));
        };
        let name = match above.is_empty() {
            true => file_name,
            false => format!("{above}/{file_name}"),
        };
        let metadata = std::fs::symlink_metadata(entry.path())?;
        if metadata.is_dir() {
            walk(&entry.path(), &name, listed)?;
            continue;
        }
        listed.push(Listed {
            name,
            path: entry.path(),
            len: metadata.len(),
        });
    }
    Ok(())
}

pub(crate) async fn resumed(into: &Path) -> Result<Option<Resume>> {
    let into = into.to_owned();
    Ok(crate::offload(move || holding(&into)).await??)
}

fn holding(into: &Path) -> io::Result<Option<Resume>> {
    let Some(manifest) = written(into)? else {
        return Ok(None);
    };
    let newest = walked(&into.join(RUNTIME))?.pop();
    Ok(newest.map(|file| Resume {
        height: manifest.tip.height,
        path: file.name,
        offset: file.len,
    }))
}

fn written(into: &Path) -> io::Result<Option<Manifest>> {
    match std::fs::read(into.join(MANIFEST)) {
        Ok(bytes) => Ok(abi::decode(&bytes).ok()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) async fn fetched(
    answer: impl Stream<Item = Result<Bytes>>,
    into: &Path,
) -> Result<Head> {
    let mut answer = std::pin::pin!(answer);
    let mut fetch = Fetch {
        into: into.to_owned(),
        held: BytesMut::new(),
        head: None,
        writing: None,
    };
    let fetched = fetch.read(&mut answer).await;
    if let Some(writing) = &mut fetch.writing {
        let _ = writing.flush().await;
    }
    fetched
}

struct Fetch {
    into: PathBuf,
    held: BytesMut,
    head: Option<Head>,
    writing: Option<Writing>,
}

/// The bytes of one part still to come, with no file where the join takes no part of its kind.
struct Writing {
    file: Option<tokio::fs::File>,
    left: u64,
}

impl Writing {
    async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.left -= bytes.len() as u64;
        match &mut self.file {
            Some(file) => file.write_all(bytes).await,
            None => Ok(()),
        }
    }

    async fn flush(&mut self) -> io::Result<()> {
        match &mut self.file {
            Some(file) => file.flush().await,
            None => Ok(()),
        }
    }
}

impl Fetch {
    async fn read(
        &mut self,
        answer: &mut (impl Stream<Item = Result<Bytes>> + Unpin),
    ) -> Result<Head> {
        loop {
            if let Some(head) = self.taken().await? {
                return Ok(head);
            }
            let broken_off = match answer.next().await {
                Some(Ok(bytes)) => {
                    self.held.extend_from_slice(&bytes);
                    continue;
                }
                Some(Err(error)) => error,
                None => protocol("the snapshot's answer ended before its end"),
            };
            if let Some(writing) = &mut self.writing {
                writing.write(&self.held.split()).await?;
            }
            return Err(broken_off);
        }
    }

    async fn taken(&mut self) -> Result<Option<Head>> {
        loop {
            if let Some(writing) = &mut self.writing {
                if writing.left == 0 {
                    writing.flush().await?;
                    self.writing = None;
                    continue;
                }
                let piece = writing.left.min(blob::PIECE_BYTES);
                let gathered = self.held.len() as u64 >= piece;
                if !gathered {
                    return Ok(None);
                }
                let take = usize::try_from(writing.left)
                    .map_or(self.held.len(), |left| left.min(self.held.len()));
                let bytes = self.held.split_to(take);
                writing.write(&bytes).await?;
                continue;
            }
            let Some(frame) = frame(&mut self.held)? else {
                return Ok(None);
            };
            match self.head.is_some() {
                false => self.head = Some(self.settled(&frame).await?),
                true if frame.is_empty() => return Ok(self.head.take()),
                true => self.writing = Some(self.opened(&frame).await?),
            }
        }
    }

    async fn settled(&self, frame: &[u8]) -> Result<Head> {
        let head: Head = abi::decode(frame).map_err(Error::Decode)?;
        let manifest = head.manifest();
        let into = self.into.clone();
        let held = crate::offload(move || written(&into)).await??;
        let holds_another_snapshot = held.as_ref() != Some(&manifest);
        if holds_another_snapshot {
            cleared(&self.into.join(RUNTIME)).await?;
            tokio::fs::create_dir_all(&self.into).await?;
            tokio::fs::write(self.into.join(MANIFEST), abi::encode(&manifest)).await?;
        }
        Ok(head)
    }

    async fn opened(&self, frame: &[u8]) -> Result<Writing> {
        let part: Part = abi::decode(frame).map_err(Error::Decode)?;
        if part.from > part.len {
            return Err(protocol(format!(
                "{} starts at {}, past its length {}",
                part.path, part.from, part.len
            )));
        }
        let left = part.len - part.from;
        let path = inside(&self.into.join(RUNTIME), &part.path)?;
        if !is_taken_in(&part.path) {
            return Ok(Writing { file: None, left });
        }
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let file = match part.from {
            0 => tokio::fs::File::create(&path).await?,
            from => {
                let file = tokio::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .await?;
                let held = file.metadata().await?.len();
                if held != from {
                    return Err(protocol(format!(
                        "{} resumes at {from} and this download holds {held} bytes of it",
                        part.path
                    )));
                }
                file
            }
        };
        Ok(Writing {
            file: Some(file),
            left,
        })
    }
}

fn frame(held: &mut BytesMut) -> Result<Option<Bytes>> {
    let Some(len) = held.first_chunk::<4>() else {
        return Ok(None);
    };
    let len = u32::from_le_bytes(*len) as usize;
    if len > node::BLOCK_BYTES {
        return Err(protocol(format!(
            "the snapshot frames {len} bytes in one header, past the {} a node message holds",
            node::BLOCK_BYTES
        )));
    }
    let whole = held.len() >= 4 + len;
    if !whole {
        return Ok(None);
    }
    let mut frame = held.split_to(4 + len);
    Ok(Some(frame.split_off(4).freeze()))
}

fn inside(runtime: &Path, path: &str) -> Result<PathBuf> {
    let relative = Path::new(path);
    let plain = !path.is_empty()
        && relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    match plain {
        true => Ok(runtime.join(relative)),
        false => Err(protocol(format!(
            "the snapshot names {path:?}, which is no path inside it"
        ))),
    }
}

async fn cleared(dir: &Path) -> io::Result<()> {
    match tokio::fs::remove_dir_all(dir).await {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        cleared => cleared,
    }
}

fn protocol(sentence: impl Into<String>) -> Error {
    Error::Decode(Refusal::new(reason::PROTOCOL, sentence))
}
