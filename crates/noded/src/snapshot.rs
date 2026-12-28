// A snapshot holds every commitment file as it stood at an epoch's last block, a manifest and the tip's
// anchor. The writer clones the files its store says were touched since the one before, and `keeper`
// makes the snapshot of them. `loans` ends a download that keeps more than the disk has room for.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use node::Node;
use state::{Store, Touched};
use statesync::{Anchor, Head};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::{mpsc, watch};

use crate::Context;

mod keeper;
mod place;
mod stream;

use keeper::{Cut, Event, Told, cloned, files_of, forgotten, removed};
pub(crate) use keeper::{Held, Keeper, Lender};
pub(crate) use place::Placing;
pub(crate) use stream::{Parts, fetched, resumed, served};

pub async fn fetch(client: &crate::Client, into: &Path) -> crate::Result<Head> {
    use futures::StreamExt as _;
    let resume = resumed(into).await?;
    let ask = crate::wire::snapshot::Ask { resume };
    let route = crate::wire::route::SNAPSHOT_LOGS;
    let response = client.opened(route, abi::encode(&ask)).await?;
    let answer = response
        .bytes_stream()
        .map(|read| read.map_err(|error| crate::Error::Client(node_client::Error::Http(error))));
    fetched(answer, into).await
}

pub(crate) const DIR: &str = node_home::names::SNAPSHOTS;
pub(crate) const MANIFEST: &str = "manifest";
pub(crate) const ANCHOR: &str = "anchor";
pub(crate) const RUNTIME: &str = "runtime";

pub(crate) enum Refused {
    Unsupported(io::Error),
    Failed(io::Error),
}

impl From<io::Error> for Refused {
    fn from(error: io::Error) -> Refused {
        Refused::Failed(error)
    }
}

impl From<Refused> for io::Error {
    fn from(refused: Refused) -> io::Error {
        match refused {
            Refused::Unsupported(error) | Refused::Failed(error) => error,
        }
    }
}

pub(crate) type Reflink = fn(&File, &File) -> Result<(), Refused>;

/// The keeper's files that the next cut goes over, as far as the writer has heard.
enum Basis {
    None,
    Copying(mpsc::UnboundedReceiver<Told>),
    Standing(mpsc::UnboundedReceiver<Told>),
    Unsupported,
}

impl Basis {
    fn heard(self) -> Basis {
        match self {
            Basis::Copying(mut told) => match told.try_recv() {
                Ok(Told::Whole) => Basis::Standing(told),
                Err(TryRecvError::Empty) => Basis::Copying(told),
                Ok(Told::Unsupported) => Basis::Unsupported,
                Ok(Told::Lost) | Err(TryRecvError::Disconnected) => Basis::None,
            },
            Basis::Standing(mut told) => match told.try_recv() {
                Err(TryRecvError::Empty) => Basis::Standing(told),
                Ok(_) | Err(TryRecvError::Disconnected) => Basis::None,
            },
            Basis::None | Basis::Unsupported => self,
        }
    }
}

pub(crate) struct Snapshots {
    dir: PathBuf,
    runtime: PathBuf,
    reflink: Reflink,
    keeper: Keeper,
    basis: Basis,
    finalized: watch::Receiver<u64>,
    epoch_length: u64,
}

impl Snapshots {
    pub(crate) fn new(
        dir: PathBuf,
        runtime: PathBuf,
        reflink: Reflink,
        keeper: Keeper,
        finalized: watch::Receiver<u64>,
        epoch_length: u64,
    ) -> Snapshots {
        Snapshots {
            dir,
            runtime,
            reflink,
            keeper,
            basis: Basis::None,
            finalized,
            epoch_length,
        }
    }

    pub(crate) fn take<E: Context>(&mut self, node: &Node<E>, height: u64, anchor: Option<Anchor>) {
        self.keep(node.host().store(), height, || {
            let anchor = anchor.ok_or("the node holds no anchor for its tip")?;
            let manifest = statesync::manifest(node).map_err(|refusal| refusal.sentence)?;
            Ok(Head {
                tip: manifest.tip,
                anchor,
                targets: manifest.targets,
            })
        });
    }

    fn keep<E: Context>(
        &mut self,
        store: &Store<E>,
        height: u64,
        head: impl FnOnce() -> Result<Head, String>,
    ) {
        if !self.due(height) {
            return;
        }
        self.basis = std::mem::replace(&mut self.basis, Basis::None).heard();
        match self.basis {
            Basis::None => self.copy(store, height),
            Basis::Copying(_) => {}
            Basis::Standing(_) => match head() {
                Ok(head) => self.cut(store, height, head),
                Err(sentence) => failed(height, &sentence),
            },
            Basis::Unsupported => store.forget_touched(),
        }
    }

    pub(crate) fn rest<E: Context>(&mut self, store: &Store<E>) {
        store.forget_touched();
        if !matches!(self.basis, Basis::Unsupported) {
            self.basis = Basis::None;
        }
    }

    fn due(&self, height: u64) -> bool {
        let next = height.saturating_add(self.epoch_length);
        *self.finalized.borrow() < next
    }

    fn copy<E: Context>(&mut self, store: &Store<E>, height: u64) {
        store.touched();
        let (told, hears) = mpsc::unbounded_channel();
        self.keeper.send(Event::Copy {
            height,
            store: store.name().to_owned(),
            told,
        });
        self.basis = Basis::Copying(hears);
    }

    fn cut<E: Context>(&mut self, store: &Store<E>, height: u64, head: Head) {
        match self.cloned(store, height, head) {
            Ok(cut) => self.keeper.send(Event::Cut(Box::new(cut))),
            Err(error) => {
                self.basis = Basis::None;
                forgotten(&self.fresh(height));
                failed(height, &error.to_string());
            }
        }
    }

    fn fresh(&self, height: u64) -> PathBuf {
        self.dir.join(format!(".{height}"))
    }

    fn cloned<E: Context>(&self, store: &Store<E>, height: u64, head: Head) -> io::Result<Cut> {
        let fresh = self.fresh(height);
        removed(&fresh)?;
        std::fs::create_dir_all(&fresh)?;
        let mut cut = Cut {
            height,
            head,
            fresh,
            cloned: Vec::new(),
            gone: Vec::new(),
            goes_on: Vec::new(),
        };
        for (prefix, touched) in store.touched() {
            let files: Vec<PathBuf> = match touched {
                Touched::Any => self.every_file(store.name(), &prefix)?,
                Touched::Only(files) => {
                    cut.goes_on.push(prefix);
                    files.into_iter().collect()
                }
            };
            for file in files {
                let to = cut.fresh.join(cut.cloned.len().to_string());
                match cloned(&self.runtime.join(&file), &to, self.reflink)? {
                    true => cut.cloned.push(file),
                    false => cut.gone.push(file),
                }
            }
        }
        Ok(cut)
    }

    fn every_file(&self, store: &str, prefix: &str) -> io::Result<Vec<PathBuf>> {
        let partitions = state::commitments(&self.runtime, store)?;
        let its_own = partitions
            .iter()
            .filter(|partition| partition.starts_with(prefix));
        let files: io::Result<Vec<Vec<PathBuf>>> = its_own
            .map(|partition| files_of(&self.runtime, partition))
            .collect();
        Ok(files?.concat())
    }
}

fn failed(height: u64, error: &str) {
    tracing::warn!(
        target: "ducktape::node",
        event = "snapshot_failed",
        height,
        error,
        reason = "snapshot_unwritten",
        "the node could not snapshot its commitments at an epoch's last block"
    );
}

#[cfg(target_os = "linux")]
pub(crate) fn reflink(copy: &File, source: &File) -> Result<(), Refused> {
    use rustix::io::Errno;
    let Err(errno) = rustix::fs::ioctl_ficlone(copy, source) else {
        return Ok(());
    };
    let unsupported = matches!(
        errno,
        Errno::OPNOTSUPP | Errno::XDEV | Errno::INVAL | Errno::NOTTY
    );
    let error = io::Error::from(errno);
    match unsupported {
        true => Err(Refused::Unsupported(error)),
        false => Err(Refused::Failed(error)),
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn reflink(_: &File, _: &File) -> Result<(), Refused> {
    Err(Refused::Unsupported(io::Error::from(
        io::ErrorKind::Unsupported,
    )))
}

#[cfg(test)]
mod tests;
