//! A placed program's feeds: bytes one of its runs says under a name, held once in this halo's memory
//! until that run ends and written from the first to each stream another run lets hear them. A stream
//! may come before the feed's first byte, and one that reads slowly holds back nobody.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use abi::{BLOCK_BYTES, Refusal, reason};
use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use tokio::sync::watch;
use tokio::task::JoinSet;

use super::lane::{Life, READ_CHUNK};

#[derive(Clone, Default)]
pub(crate) struct Feeds(Arc<Shared>);

#[derive(Default)]
struct Shared {
    feeds: Mutex<HashMap<Vec<u8>, Feed>>,
    telling: Mutex<JoinSet<()>>,
}

type Feed = Arc<watch::Sender<Said>>;

#[derive(Default)]
struct Said {
    bytes: Vec<u8>,
    stage: Stage,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Unsaid,
    Begun,
    Over,
}

/// The feeds one run says, over once it ends.
pub(crate) struct Saying {
    feeds: Feeds,
    said: Mutex<BTreeMap<Vec<u8>, Feed>>,
}

/// One hearer's place in a feed.
struct Hearing {
    feeds: Feeds,
    name: Vec<u8>,
    said: Option<watch::Receiver<Said>>,
    heard: usize,
}

impl Feeds {
    pub(crate) fn saying(&self) -> Saying {
        Saying {
            feeds: self.clone(),
            said: Mutex::default(),
        }
    }

    /// Writes the feed on `writer` until the feed is over or the stream's `life` is.
    pub(crate) fn tell<W>(&self, name: Vec<u8>, writer: Arc<tokio::sync::Mutex<W>>, life: Life)
    where
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let hearing = self.hearing(name);
        let mut telling = self.telling();
        while telling.try_join_next().is_some() {}
        telling.spawn(async move {
            let mut writer = writer.lock().await;
            life.lived(told(hearing, &mut *writer)).await;
        });
    }

    pub(crate) async fn end(&self) {
        let mut telling = std::mem::take(&mut *self.telling());
        telling.shutdown().await;
    }

    fn hearing(&self, name: Vec<u8>) -> Hearing {
        let said = self.feeds().entry(name.clone()).or_default().subscribe();
        Hearing {
            feeds: self.clone(),
            name,
            said: Some(said),
            heard: 0,
        }
    }

    fn begin(&self, name: &[u8]) -> Result<Feed, Refusal> {
        let mut feeds = self.feeds();
        let feed = feeds.entry(name.to_vec()).or_default();
        let said_by_another_run = feed.borrow().stage != Stage::Unsaid;
        if said_by_another_run {
            return Err(Refusal::new(
                reason::WRONG_STATE,
                format!("another run says the feed {}", hex::encode(name)),
            ));
        }
        feed.send_modify(|said| said.stage = Stage::Begun);
        Ok(feed.clone())
    }

    fn feeds(&self) -> MutexGuard<'_, HashMap<Vec<u8>, Feed>> {
        self.0
            .feeds
            .lock()
            .expect("the feeds lock is never poisoned")
    }

    fn telling(&self) -> MutexGuard<'_, JoinSet<()>> {
        self.0
            .telling
            .lock()
            .expect("the telling lock is never poisoned")
    }
}

impl Saying {
    pub(crate) fn feeds(&self) -> &Feeds {
        &self.feeds
    }

    pub(crate) fn say(&self, name: Vec<u8>, bytes: &[u8]) -> Result<(), Refusal> {
        let mut said = self.said.lock().expect("a run's feeds are never poisoned");
        let feed = match said.get(&name) {
            Some(feed) => feed.clone(),
            None => {
                let feed = self.feeds.begin(&name)?;
                said.insert(name, feed.clone());
                feed
            }
        };
        let grown = feed.borrow().bytes.len() + bytes.len();
        if grown > BLOCK_BYTES {
            return Err(Refusal::new(
                reason::CAPACITY,
                format!("a feed holds at most {BLOCK_BYTES} bytes, and this makes {grown}"),
            ));
        }
        feed.send_modify(|said| said.bytes.extend_from_slice(bytes));
        Ok(())
    }
}

impl Drop for Saying {
    fn drop(&mut self) {
        let said = self
            .said
            .get_mut()
            .expect("a run's feeds are never poisoned");
        let mut feeds = self.feeds.feeds();
        for (name, feed) in std::mem::take(said) {
            feeds.remove(&name);
            feed.send_modify(|said| said.stage = Stage::Over);
        }
    }
}

impl Hearing {
    /// The bytes not heard yet, waiting while there are none; `None` once the feed is over.
    async fn next(&mut self) -> Option<Vec<u8>> {
        let heard = self.heard;
        let feed = self.said.as_mut()?;
        let said = feed
            .wait_for(|said| said.bytes.len() > heard || said.stage == Stage::Over)
            .await
            .ok()?;
        self.heard = said.bytes.len().min(heard + READ_CHUNK);
        let more = said.bytes[heard..self.heard].to_vec();
        (!more.is_empty()).then_some(more)
    }
}

impl Drop for Hearing {
    fn drop(&mut self) {
        let mut feeds = self.feeds.feeds();
        self.said = None;
        let nobody_says_or_hears_it = feeds
            .get(&self.name)
            .is_some_and(|feed| feed.receiver_count() == 0 && feed.borrow().stage == Stage::Unsaid);
        if nobody_says_or_hears_it {
            feeds.remove(&self.name);
        }
    }
}

async fn told<W: AsyncWrite + Unpin>(mut hearing: Hearing, writer: &mut W) {
    while let Some(bytes) = hearing.next().await {
        if writer.write_all(&bytes).await.is_err() {
            return;
        }
    }
    let _ = writer.shutdown().await;
}
