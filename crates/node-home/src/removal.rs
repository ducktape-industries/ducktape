//! A workspace's node taken off this computer: it stops, the service manager lets it go, and what it wrote here goes with
//! it, its key and its copy of the chain among them. No frame reaches any of that, so it is a computer's own to do. That
//! the computer leaves its network is a frame, sent before by whoever may send it: here the network is only asked whether
//! it still counts on this node, since the others stop where one they wait for goes without a word.
use std::path::{Path, PathBuf};

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use node_client::{Client, carrier, recorded};

use crate::{Error, Workspace, lifetime, names, web};

/// What a removal goes on over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    /// Nothing: the network has let the computer go.
    Nothing,
    /// The end of a network this node is the last validator of.
    ItsNetwork,
    /// Whatever the network says, and where nobody can ask it.
    Anything,
}

/// What a network counts one of its computers as, by the computer's own node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counted {
    /// Nothing: it may go.
    Out,
    /// Its last validator, so the network ends with it.
    Last,
    /// A member or a listed halo, so it is taken out first.
    In,
    /// Out, and a validator of the epoch that is open, which waits for its votes until it closes.
    Awaited,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("the network counts this computer as one of its own: `ducktape leave` takes it out")]
    In,
    #[error("this node is its network's last validator, so the network ends with it, for everyone")]
    Last,
    #[error("no node is in {0}")]
    Nowhere(String),
    #[error("whether the network counts on this node is not known: {0}")]
    Unasked(String),
    #[error("this account may not delete it: {0}")]
    NotAllowed(String),
    #[error("{0}")]
    Failed(String),
}

/// What a removal left where the workspace was, none of it a node's: other files of its person, and their wallets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    pub workspace: PathBuf,
    pub left: Vec<PathBuf>,
}

/// What a workspace holds a network by. It goes first, so a removal that was cut short finds no network to ask after and
/// goes on.
const HELD_BY: [&str; 2] = [names::HALO_NODE, names::DESCRIPTOR];

/// What keeps a node from starting in the workspace while the rest goes, and the key that says one was here. It goes
/// last, in this order.
const LAST: [&str; 5] = [
    names::STOPPED,
    names::HOLD_RECORD,
    names::HOLD,
    names::TURN,
    names::IDENTITY,
];

/// Whether a file or a folder of this name in a workspace is what its node wrote there, and goes with it.
pub fn is_a_nodes(name: &str) -> bool {
    names::ALL.contains(&name) || web::is_web_folder(name)
}

/// Takes the workspace's node off this computer once its network lets it, or as far as `over` goes on without that.
/// `awaits` is told as [`let_go`] tells it.
pub async fn remove(
    workspace: &Workspace,
    over: Over,
    awaits: impl FnMut(),
) -> Result<Removed, Refused> {
    let is_a_nodes_home = holds_a_network(workspace) || workspace.identity_path().exists();
    if !is_a_nodes_home {
        return Err(Refused::Nowhere(workspace.dir().display().to_string()));
    }
    let_go(workspace, over, awaits).await?;
    let workspace = workspace.clone();
    let removed = tokio::task::spawn_blocking(move || taken_off(&workspace)).await;
    removed.map_err(|broken| Refused::Failed(broken.to_string()))?
}

/// What the network counts a computer as that acts with `node` and with the other `keys`, by the node `client` reaches.
pub async fn counted(
    client: &Client,
    node: &PrivateKey,
    keys: &[PrivateKey],
) -> node_client::Result<Counted> {
    let bytes = |key: &PrivateKey| key.public_key().as_ref().to_vec();
    let me = bytes(node);
    let status = client.status().await?;
    let validators = carrier::validators(client, node, &status).await?;
    if validators == [me.as_slice()] {
        return Ok(Counted::Last);
    }
    let members = carrier::members(client, node, &status).await?;
    if members.iter().any(|member| member.key == me) {
        return Ok(Counted::In);
    }
    for key in keys.iter().chain([node]) {
        if carrier::listed(client, node, &status, bytes(key)).await? {
            return Ok(Counted::In);
        }
    }
    let status = client.status().await?;
    let open = recorded(client, node, &status, status.epoch_after_the_tip()).await?;
    Ok(match open.validators.contains(&me) {
        true => Counted::Awaited,
        false => Counted::Out,
    })
}

/// Whether a network may count on what runs in the workspace. A halo its network took off the list has ended by itself,
/// so there is nobody left to ask and nothing to ask about.
fn holds_a_network(workspace: &Workspace) -> bool {
    let holds = |name: &str| workspace.dir().join(name).exists();
    let is_listed = holds(names::HALO_NODE) && workspace.unlisted().is_none();
    holds(names::DESCRIPTOR) || is_listed
}

/// Waits until the workspace's network goes on without its node, which may stop from then on: what [`remove`] waits for
/// first, and all there is to wait for where the workspace stays. `awaits` is told each time an open epoch turns out to
/// need the node's votes still, the first time before any wait. A workspace that holds no network is waited for by none.
pub async fn let_go(
    workspace: &Workspace,
    over: Over,
    awaits: impl FnMut(),
) -> Result<(), Refused> {
    let asks_nobody = over == Over::Anything || !holds_a_network(workspace);
    if asks_nobody {
        return Ok(());
    }
    let unread = |error: Error| Refused::Unasked(error.to_string());
    let node = workspace.identity().map_err(unread)?;
    let beside = workspace.halo_beside().map_err(unread)?;
    let at = workspace.http().map_err(unread)?;
    let client = Client::new(format!("http://{at}")).asking_as(node.clone());
    let_go_by(&client, &node, beside.as_slice(), over, awaits).await
}

async fn let_go_by(
    client: &Client,
    node: &PrivateKey,
    keys: &[PrivateKey],
    over: Over,
    mut awaits: impl FnMut(),
) -> Result<(), Refused> {
    let unanswered = |error: node_client::Error| Refused::Unasked(error.to_string());
    let mut heads = client.heads().await.map_err(unanswered)?;
    loop {
        let counted = counted(client, node, keys).await;
        match counted.map_err(unanswered)? {
            Counted::Out => return Ok(()),
            Counted::Last if over == Over::ItsNetwork => return Ok(()),
            Counted::Last => return Err(Refused::Last),
            Counted::In => return Err(Refused::In),
            Counted::Awaited => awaits(),
        }
        let Some(head) = heads.next().await else {
            let ended = "the node stopped telling its blocks";
            return Err(Refused::Unasked(ended.to_owned()));
        };
        head.map_err(unanswered)?;
    }
}

fn taken_off(workspace: &Workspace) -> Result<Removed, Refused> {
    let kept = lifetime::ended_for_good(workspace).map_err(Refused::Failed)?;
    let dir = workspace.dir();
    let mut left = emptied(dir)?;
    drop(kept);
    let keys_elsewhere = workspace.keys_dir() != dir;
    if keys_elsewhere {
        let keys = [workspace.identity_path(), workspace.halo().identity_path()];
        left.extend(keys.into_iter().filter(|key| key.exists()));
    }
    left.sort();
    #[cfg(target_os = "macos")]
    crate::mac_app::goes_with_the_last().map_err(Refused::Failed)?;
    Ok(Removed {
        workspace: dir.to_owned(),
        left,
    })
}

/// Deletes what a node or a halo wrote in its workspace `dir`, and the folder where that was all, and answers what stays.
/// The halo beside a node writes in a workspace of its own within, which is emptied the same way. It ends nothing and asks
/// nobody: it is for whoever runs there itself, as an app does with its halo, and has stopped.
pub fn emptied(dir: &Path) -> Result<Vec<PathBuf>, Refused> {
    let (written, mut left) = written(dir)?;
    for path in written {
        match is_a_halos(&path) {
            true => left.extend(emptied(&path)?),
            false => gone(&path)?,
        }
    }
    if left.is_empty() {
        std::fs::remove_dir(dir).map_err(|error| said(dir, error))?;
    }
    Ok(left)
}

/// What [`emptied`] would leave of a workspace `dir`, with nothing deleted.
pub fn stays(dir: &Path) -> Result<Vec<PathBuf>, Refused> {
    let (written, mut left) = written(dir)?;
    for path in written.iter().filter(|path| is_a_halos(path)) {
        left.extend(stays(path)?);
    }
    Ok(left)
}

/// The workspace of its own a node's halo writes in, within the node's.
fn is_a_halos(path: &Path) -> bool {
    name(path) == names::HALO && is_a_folder(path)
}

/// What is in `dir`: what a node wrote there, in the order it goes, and what none did.
fn written(dir: &Path) -> Result<(Vec<PathBuf>, Vec<PathBuf>), Refused> {
    let entries = entries(dir)?.into_iter();
    let (mut written, left): (Vec<_>, Vec<_>) = entries.partition(|path| is_a_nodes(name(path)));
    written.sort_by_key(|path| {
        let last = LAST.iter().position(|last| *last == name(path));
        (last, !HELD_BY.contains(&name(path)))
    });
    Ok((written, left))
}

fn name(path: &Path) -> &str {
    let name = path.file_name().and_then(|name| name.to_str());
    name.unwrap_or_default()
}

fn entries(dir: &Path) -> Result<Vec<PathBuf>, Refused> {
    let entries = std::fs::read_dir(dir).map_err(|error| said(dir, error))?;
    entries
        .map(|entry| Ok(entry.map_err(|error| said(dir, error))?.path()))
        .collect()
}

/// A link to one is none: whoever deletes it leaves what it leads to.
fn is_a_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|there| there.is_dir())
}

fn gone(path: &Path) -> Result<(), Refused> {
    let removed = match is_a_folder(path) {
        true => std::fs::remove_dir_all(path),
        false => std::fs::remove_file(path),
    };
    match removed {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(said(path, error)),
        _ => Ok(()),
    }
}

fn said(path: &Path, error: std::io::Error) -> Refused {
    let refused = match error.kind() {
        std::io::ErrorKind::PermissionDenied => Refused::NotAllowed,
        _ => Refused::Failed,
    };
    refused(Error::io(path.display(), error).to_string())
}

#[cfg(test)]
mod tests;
