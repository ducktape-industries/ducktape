//! A dialogue with a kept command, both ends: the halo writes the command's input through a FIFO the
//! keeper holds open, the keeper copies its output into a file as it comes and tells each piece
//! through a second FIFO, and a halo that starts again reads on from where the last one was.
#[cfg(test)]
mod tests;

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustix::fs::{Mode, OFlags, fcntl_setfl};
use tokio::net::unix::pipe;

use super::asks::{drained, fifo};
use super::compute::keep;

const INPUT: &str = "input";
const OUTPUT: &str = "output";
const TOLD: &str = "told";
const PIECE: usize = 1 << 16;
const MOST_AT_ONCE: u64 = 1 << 20;

pub(crate) fn made(folder: &Path) -> io::Result<()> {
    fifo(&folder.join(INPUT))?;
    fifo(&folder.join(TOLD))
}

/// The keeper's end. It holds the input open for writing, so a halo that goes ends no input.
pub(crate) struct Copying {
    _input: File,
    output: File,
    told: File,
}

impl Copying {
    /// The input as the command reads it, whose last reader the command is: what is written once it
    /// is gone fails.
    pub(crate) fn opened(folder: &Path) -> io::Result<(File, Copying)> {
        let input = folder.join(INPUT);
        let opened = |at: &Path, how: OFlags| {
            rustix::fs::open(at, how | OFlags::CLOEXEC, Mode::empty()).map(File::from)
        };
        let read = opened(&input, OFlags::RDONLY | OFlags::NONBLOCK)?;
        let held = opened(&input, OFlags::WRONLY)?;
        fcntl_setfl(&read, OFlags::empty())?;
        let copying = Copying {
            _input: held,
            output: (OpenOptions::new().append(true).create(true)).open(folder.join(OUTPUT))?,
            told: opened(&folder.join(TOLD), OFlags::RDWR | OFlags::NONBLOCK)?,
        };
        Ok((read, copying))
    }

    /// A FIFO too full for one more byte has told the halo already.
    pub(crate) fn copied(mut self, mut from: impl Read) -> io::Result<()> {
        let mut piece = vec![0; PIECE];
        loop {
            let read = match from.read(&mut piece) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                read => read?,
            };
            if read == 0 {
                return Ok(());
            }
            self.output.write_all(&piece[..read])?;
            let _ = rustix::io::write(&self.told, &[0]);
        }
    }
}

/// The halo's end.
pub(crate) struct Dialogue {
    folder: PathBuf,
    told: tokio::sync::Mutex<pipe::Receiver>,
    writing: Arc<tokio::sync::Mutex<()>>,
}

impl Dialogue {
    pub(crate) fn opened(folder: &Path) -> io::Result<Dialogue> {
        let told = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(folder.join(TOLD))?;
        Ok(Dialogue {
            folder: folder.to_owned(),
            told: tokio::sync::Mutex::new(pipe::Receiver::from_file(told)?),
            writing: Arc::default(),
        })
    }

    /// Written on a thread of its own that holds the turn, so what is asked and let go is still
    /// written whole before the next.
    pub(crate) async fn write(&self, bytes: Vec<u8>) -> io::Result<()> {
        let turn = self.writing.clone().lock_owned().await;
        let at = self.folder.join(INPUT);
        let writing = keep::apart(move || {
            let _turn = turn;
            written(&at, &bytes)
        });
        writing.await.map_err(io::Error::other)?
    }

    /// What the command wrote past `from`, waited for where there is nothing yet. One who waits holds up
    /// none who asks for what is there.
    pub(crate) async fn said(&self, from: u64) -> io::Result<Vec<u8>> {
        let there = self.past(from).await?;
        if !there.is_empty() {
            return Ok(there);
        }
        let told = self.told.lock().await;
        loop {
            drained(&told)?;
            let said = self.past(from).await?;
            if !said.is_empty() {
                return Ok(said);
            }
            told.readable().await?;
        }
    }

    pub(crate) async fn past(&self, from: u64) -> io::Result<Vec<u8>> {
        let output = self.folder.join(OUTPUT);
        let read = tokio::task::spawn_blocking(move || past(&output, from)).await;
        read.map_err(io::Error::other)?
    }
}

fn written(at: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut input = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(at)?;
    fcntl_setfl(&input, OFlags::empty())?;
    input.write_all(bytes)
}

fn past(output: &Path, from: u64) -> io::Result<Vec<u8>> {
    let mut output = match File::open(output) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        opened => opened?,
    };
    output.seek(SeekFrom::Start(from))?;
    let mut said = Vec::new();
    output.take(MOST_AT_ONCE).read_to_end(&mut said)?;
    Ok(said)
}
