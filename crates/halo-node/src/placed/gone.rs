//! When a row of a program's state goes, told to whoever does something only while it stands. A prefix is
//! followed once for all that wait on rows under it, apart from what its placement follows and is handed,
//! and let go with the last of them. A row is gone where it is absent at a height no lower than one its
//! asker has read, so a node that is behind takes none away.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};

use abi::role::halo::http::While;
use abi::{ProgramId, Refusal, reason};
use futures::{Stream, StreamExt as _};
use node_client::Client;
use node_client::wire::{Head, Pushed};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use super::TARGET;
use super::follow::opened;

type Prefix = (ProgramId, Vec<u8>);

#[derive(Default)]
pub(crate) struct Followed(Mutex<BTreeMap<Prefix, Weak<Following>>>);

struct Following {
    told: watch::Receiver<Option<Standing>>,
    task: AbortHandle,
}

impl Drop for Following {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The keys under a prefix that stood at `height`.
struct Standing {
    height: u64,
    keys: BTreeSet<Vec<u8>>,
}

impl Standing {
    fn lacks(&self, key: &[u8], read_at: u64) -> Option<u64> {
        let lacks = self.height >= read_at && !self.keys.contains(key);
        lacks.then_some(self.height)
    }

    fn wrote(&mut self, height: u64, writes: Vec<(Vec<u8>, Option<Vec<u8>>)>) {
        self.height = height;
        for (key, value) in writes {
            match value {
                Some(_) => self.keys.insert(key),
                None => self.keys.remove(&key),
            };
        }
    }
}

impl Followed {
    /// Answers once `row`, which its asker read at `read_at`, is gone, with a height it is gone at.
    pub(crate) fn gone(
        &self,
        client: &Client,
        newest: &watch::Sender<Option<Head>>,
        row: While,
        read_at: u64,
    ) -> Result<impl Future<Output = u64> + Send + use<>, Refusal> {
        let While {
            program,
            under,
            key,
        } = row;
        if !key.starts_with(&under) {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                "the row's key does not begin with the prefix it is said to be under",
            ));
        }
        let following = self.following((program, under), |(program, under), told| {
            followed(client.clone(), newest.subscribe(), program, under, told)
        });
        Ok(async move { lacked(&following, &key, read_at).await })
    }

    fn following<F>(
        &self,
        prefix: Prefix,
        follow: impl FnOnce(Prefix, watch::Sender<Option<Standing>>) -> F,
    ) -> Arc<Following>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let mut held = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(following) = held.get(&prefix).and_then(Weak::upgrade) {
            return following;
        }
        held.retain(|_, following| following.strong_count() > 0);
        let (tell, told) = watch::channel(None);
        let task = tokio::spawn(follow(prefix.clone(), tell)).abort_handle();
        let following = Arc::new(Following { told, task });
        held.insert(prefix, Arc::downgrade(&following));
        following
    }
}

async fn lacked(following: &Following, key: &[u8], read_at: u64) -> u64 {
    let mut told = following.told.clone();
    loop {
        let gone_at =
            (told.borrow_and_update().as_ref()).and_then(|standing| standing.lacks(key, read_at));
        if let Some(gone_at) = gone_at {
            return gone_at;
        }
        let the_halo_hears_no_more = told.changed().await.is_err();
        if the_halo_hears_no_more {
            return std::future::pending().await;
        }
    }
}

async fn followed(
    client: Client,
    mut heads: watch::Receiver<Option<Head>>,
    program: ProgramId,
    under: Vec<u8>,
    tell: watch::Sender<Option<Standing>>,
) {
    let prefixes = [under];
    let open = || client.follow(&program, &prefixes);
    let refused = |why: String| {
        tracing::info!(
            target: TARGET,
            event = "row_unfollowed",
            %program,
            %why,
            "the halo can't hear whether a row stands that a request was sent for; it asks again at each head, and the request goes on"
        );
        std::future::ready(())
    };
    while let Some(stream) = opened(&mut heads, open, refused).await {
        heard(stream, &tell).await;
    }
}

async fn heard(
    mut stream: impl Stream<Item = node_client::Result<Pushed>> + Unpin,
    tell: &watch::Sender<Option<Standing>>,
) {
    let mut seed = BTreeSet::new();
    while let Some(Ok(pushed)) = stream.next().await {
        match pushed {
            Pushed::Seed { entries, .. } => seed.extend(entries.into_iter().map(|(key, _)| key)),
            Pushed::Seeded { height } => {
                let keys = std::mem::take(&mut seed);
                tell.send_replace(Some(Standing { height, keys }));
            }
            Pushed::Block { height, writes, .. } => tell.send_modify(|standing| {
                if let Some(standing) = standing {
                    standing.wrote(height, writes);
                }
            }),
            Pushed::Answer { .. } | Pushed::Flushed { .. } => {}
        }
    }
}
