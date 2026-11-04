//! The requests this node ran a service's endpoint for, kept in a file until egress no longer
//! assigns them, so that a request taken before a restart does not run again. One thread serves
//! takes and prunes in the order they are asked.
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use tokio::sync::oneshot;

enum Asked {
    Take(u64, oneshot::Sender<Result<(), String>>),
    Assigned(BTreeSet<u64>),
}

pub struct Taken {
    asks: mpsc::Sender<Asked>,
}

struct Kept {
    file: PathBuf,
    ids: Option<BTreeSet<u64>>,
}

fn read(file: &Path) -> io::Result<BTreeSet<u64>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let id = |line: &str| {
        line.parse::<u64>().map_err(|error| {
            let said = format!("{}: {line:?} is no request id: {error}", file.display());
            io::Error::new(io::ErrorKind::InvalidData, said)
        })
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(id)
        .collect()
}

fn kept(file: &Path, ids: &BTreeSet<u64>) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let text: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let fresh = file.with_extension("new");
    std::fs::write(&fresh, text)?;
    std::fs::rename(fresh, file)
}

fn gone(id: u64) -> String {
    format!("request {id} did not run: the requests taken are no longer kept")
}

impl Kept {
    fn take(&mut self, id: u64) -> Result<(), String> {
        let ids = match self.ids.as_mut() {
            Some(ids) => ids,
            None => {
                let read = read(&self.file).map_err(|error| {
                    format!("request {id} did not run: the requests taken do not read: {error}")
                })?;
                self.ids.insert(read)
            }
        };
        let again = !ids.insert(id);
        if again {
            return Err(format!(
                "request {id} was taken before this node restarted, so it does not run again"
            ));
        }
        if let Err(error) = kept(&self.file, ids) {
            ids.remove(&id);
            return Err(format!(
                "request {id} did not run: that it was taken could not be kept: {error}"
            ));
        }
        Ok(())
    }

    fn assigned(&mut self, open: &BTreeSet<u64>) {
        let ids = match self.ids.as_mut() {
            Some(ids) => ids,
            None => match read(&self.file) {
                Ok(read) => self.ids.insert(read),
                Err(_) => return,
            },
        };
        let before = ids.len();
        ids.retain(|id| open.contains(id));
        let pruned = ids.len() != before;
        if pruned {
            let _ = kept(&self.file, ids);
        }
    }
}

impl Taken {
    pub fn at(file: PathBuf) -> Taken {
        let (asks, asked) = mpsc::channel();
        let mut kept = Kept { file, ids: None };
        std::thread::spawn(move || {
            for ask in asked {
                match ask {
                    Asked::Take(id, said) => {
                        let _ = said.send(kept.take(id));
                    }
                    Asked::Assigned(open) => kept.assigned(&open),
                }
            }
        });
        Taken { asks }
    }

    pub async fn take(&self, id: u64) -> Result<(), String> {
        let (said, heard) = oneshot::channel();
        self.asks
            .send(Asked::Take(id, said))
            .map_err(|_| gone(id))?;
        heard.await.map_err(|_| gone(id))?
    }

    pub fn assigned(&self, open: BTreeSet<u64>) {
        let _ = self.asks.send(Asked::Assigned(open));
    }
}
