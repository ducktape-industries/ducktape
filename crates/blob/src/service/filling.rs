// One entry of an upload as its bytes arrive, a piece at a time: written once into its staging file
// and through one Hasher on a thread beside the runtime, then named by its framing and hash or refused.

use std::io::Write as _;

use abi::{BlobHeader, BlobId, Refusal, reason};

use super::{Temp, unstored};
use crate::contract::Entry;
use crate::store::HEADER_BYTES;
use crate::{Blobs, Hasher, parse_header};

pub(super) struct Filling {
    entry: Entry,
    upload: u64,
    temp: Temp,
    /// Open only while bytes come: a put sent in parts waits for the next over no connection, so
    /// nothing bounds how many do.
    file: Option<std::fs::File>,
    hasher: Hasher,
    framing: Framing,
    written: u64,
}

pub(super) struct Filled {
    pub(super) id: BlobId,
    pub(super) upload: u64,
    pub(super) temp: Temp,
}

enum Framing {
    /// The header's bytes so far, its NUL not seen yet.
    Reading(Vec<u8>),
    /// The header and the bytes it takes, its NUL counted.
    Read { header: BlobHeader, bytes: u64 },
    /// No header: no NUL within the bytes a header may take, or one that does not parse.
    Unframed,
}

impl Filling {
    pub(super) fn new(
        store: &Blobs,
        entry: &Entry,
        last_landing: u64,
        upload: u64,
    ) -> Result<Filling, Refusal> {
        let path = store
            .staging(&entry.id, last_landing, upload)
            .map_err(unstored)?;
        Ok(Filling {
            entry: entry.clone(),
            upload,
            temp: Temp { path },
            file: None,
            hasher: Hasher::new(entry.id.kind()),
            framing: Framing::Reading(Vec::new()),
            written: 0,
        })
    }

    pub(super) fn written(&self) -> u64 {
        self.written
    }

    pub(super) fn left(&self) -> u64 {
        self.entry.len - self.written
    }

    pub(super) async fn fill(mut self, piece: &mut Vec<u8>) -> Result<Filling, Refusal> {
        let mut bytes = std::mem::take(piece);
        let filled = disk::cpus::spawn_computing(move || {
            self.write(&bytes)?;
            bytes.clear();
            Ok::<_, std::io::Error>((self, bytes))
        });
        let (filling, room) = filled.await.map_err(unstored)?.map_err(unstored)?;
        *piece = room;
        Ok(filling)
    }

    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let mut file = match self.file.take() {
            Some(file) => file,
            None => self.temp.opened(self.written)?,
        };
        disk::cpus::storing(|| file.write_all(bytes))?;
        self.file = Some(file);
        self.hasher.update(bytes);
        self.framing.read(bytes);
        self.written += bytes.len() as u64;
        Ok(())
    }

    /// Its bytes so far, waiting for more.
    pub(super) fn paused(self) -> Filling {
        Filling { file: None, ..self }
    }

    pub(super) fn filled(self) -> Result<Filled, Refusal> {
        let Filling {
            entry,
            upload,
            temp,
            file,
            hasher,
            framing,
            written,
        } = self;
        drop(file);
        let every_byte_written = written == entry.len;
        let framed_as_named = framing.names(&entry);
        let carries_the_entry = every_byte_written && framed_as_named;
        if !carries_the_entry {
            return Err(misnamed(&entry));
        }
        let hashed = hasher.finish()?;
        let named = hashed == entry.id;
        if !named {
            return Err(misnamed(&entry));
        }
        Ok(Filled {
            id: entry.id,
            upload,
            temp,
        })
    }
}

impl Framing {
    fn read(&mut self, bytes: &[u8]) {
        let Framing::Reading(head) = self else {
            return;
        };
        let room = (HEADER_BYTES as usize).saturating_sub(head.len());
        let seen = &bytes[..bytes.len().min(room)];
        let Some(nul) = seen.iter().position(|&byte| byte == 0) else {
            head.extend_from_slice(seen);
            let no_nul_where_a_header_fits = head.len() as u64 >= HEADER_BYTES;
            if no_nul_where_a_header_fits {
                *self = Framing::Unframed;
            }
            return;
        };
        head.extend_from_slice(&seen[..nul]);
        let bytes = head.len() as u64 + 1;
        let parsed = parse_header(head);
        *self = match parsed {
            Some(header) => Framing::Read { header, bytes },
            None => Framing::Unframed,
        };
    }

    fn names(&self, entry: &Entry) -> bool {
        let Framing::Read { header, bytes } = self else {
            return false;
        };
        let kinded = header.kind == entry.kind;
        let sized = bytes.checked_add(header.len) == Some(entry.len);
        kinded && sized
    }
}

pub(super) fn misnamed(entry: &Entry) -> Refusal {
    Refusal::new(
        reason::INVALID_INPUT,
        format!(
            "the upload does not carry {:?} as a {} blob of {} framed bytes",
            entry.id, entry.kind, entry.len
        ),
    )
}
