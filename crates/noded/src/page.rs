//! Which web app a node serves for its network: the archive the validators voted for, and while they voted for none,
//! the one in the release channel's programs pack. The page it has stays up until that one is placed.
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::BlobId;
use abi::open::Open;
use abi::web::KIND;
use node_home::Web;
use tokio::sync::watch;

use crate::catalog::online::Online;
use crate::{Context, Daemon, Result};

const FILE: &str = "web.tar.zst";
const UNREAD: &str = "this node cannot read what the vote names: that takes a newer node";

pub(crate) type Named = Open<abi::web::Web>;

type Taken = std::result::Result<(BlobId, Vec<u8>), String>;

/// Where a node takes a web app from.
pub(crate) trait Archives {
    fn voted(
        &self,
        archive: BlobId,
    ) -> impl Future<Output = std::result::Result<Vec<u8>, String>> + Send;
    fn released(&self) -> String;
    fn pack(&self) -> impl Future<Output = std::result::Result<PathBuf, String>> + Send;
}

impl<E: Context> Archives for Arc<Daemon<E>> {
    async fn voted(&self, archive: BlobId) -> std::result::Result<Vec<u8>, String> {
        let fetching = self.blobs.fetch(archive, halo::Class::Critical);
        fetching.landed().await;
        let framed = self.blobs.store().framed(&archive);
        let framed = framed.map_err(|error| error.to_string())?;
        let framed = framed.ok_or("this node does not hold its bytes")?;
        let (_, body) = blob::parse(&framed).ok_or("its bytes are not a framed blob")?;
        Ok(body.to_vec())
    }

    fn released(&self) -> String {
        released(&self.catalog)
    }

    async fn pack(&self) -> std::result::Result<PathBuf, String> {
        let shelf = self.catalog.newest().await;
        let shelf = shelf.map_err(|refusal| refusal.sentence)?;
        Ok(shelf.folder().to_owned())
    }
}

pub(crate) fn released(online: &Online) -> String {
    format!("the one in the programs pack {} names", online.release())
}

pub(crate) fn told(voted: &watch::Sender<Option<Named>>, named: Option<Named>) {
    voted.send_if_modified(|held| {
        let moved = *held != named;
        *held = named;
        moved
    });
}

/// The archive a vote names, or why it is not read, and the words that say which page a node takes for it.
fn asked_for(
    voted: &Option<Named>,
    archives: &impl Archives,
) -> (Option<std::result::Result<BlobId, &'static str>>, String) {
    let named = voted
        .as_ref()
        .map(|named| named.read().map(|web| web.archive).ok_or(UNREAD));
    let page = match named {
        Some(Ok(archive)) => {
            format!("the archive {} the vote names", abi::hex(archive.digest()))
        }
        Some(Err(_)) => "the one the vote names".to_owned(),
        None => archives.released(),
    };
    (named, page)
}

/// Says which page is on its way, before the server that answers from the placement starts: `following` takes it.
pub(crate) fn announced(web: &Web, voted: &Option<Named>, archives: &impl Archives) {
    if web.takes_archives() {
        let (_, page) = asked_for(voted, archives);
        web.awaits(&page);
    }
}

pub(crate) async fn following(
    web: Web,
    mut voted: watch::Receiver<Option<Named>>,
    archives: impl Archives,
) {
    if !web.takes_archives() {
        return;
    }
    loop {
        let (named, page) = asked_for(&voted.borrow_and_update(), &archives);
        let archive = named.and_then(std::result::Result::ok);
        let served = archive.is_some_and(|archive| web.keeps(&archive, &page));
        if !served {
            web.awaits(&page);
            let taken = tokio::select! {
                taken = taken(named, &archives) => taken,
                moved = voted.changed() => match moved {
                    Ok(()) => continue,
                    Err(_) => return,
                },
            };
            placed(&web, &page, taken).await;
        }
        if voted.changed().await.is_err() {
            return;
        }
    }
}

async fn taken(
    named: Option<std::result::Result<BlobId, &str>>,
    archives: &impl Archives,
) -> Taken {
    match named.transpose()? {
        Some(archive) => Ok((archive, archives.voted(archive).await?)),
        None => packed(&archives.pack().await?).await,
    }
}

/// Places the page a pack holds. Whoever starts it has said that this page is on its way.
pub(crate) async fn from_pack(web: Web, page: String, pack: impl Future<Output = Result<PathBuf>>) {
    let taken = match pack.await {
        Ok(folder) => packed(&folder).await,
        Err(error) => Err(error.to_string()),
    };
    placed(&web, &page, taken).await;
}

async fn packed(folder: &Path) -> Taken {
    let path = folder.join(FILE);
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let framed = blob::frame(KIND, &bytes).map_err(|refusal| refusal.sentence)?;
    let entry = blob::contract::Entry::of(&framed).ok_or("its bytes make no blob")?;
    Ok((entry.id, bytes))
}

async fn placed(web: &Web, page: &str, taken: Taken) {
    match taken {
        Ok((archive, bytes)) => web.place(archive, bytes, page).await,
        Err(reason) => web.lacks(page, &reason),
    }
}

#[cfg(test)]
mod tests;
