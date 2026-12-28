use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use abi::BlobId;
use abi::open::Open;
use node_home::{Placement, Web};
use tokio::sync::{Notify, watch};

use super::{Archives, FILE, Named, UNREAD, announced, following, from_pack, told};
use crate::Workspace;

const PACK: &str = "the one in the pack under test";

fn archive(byte: u8) -> BlobId {
    BlobId::Sha256([byte; 32])
}

fn packed(files: &[(&str, &str)]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (path, text) in files {
        let mut head = tar::Header::new_gnu();
        head.set_size(text.len() as u64);
        head.set_mode(0o644);
        head.set_cksum();
        tar.append_data(&mut head, path, text.as_bytes()).unwrap();
    }
    zstd::encode_all(&tar.into_inner().unwrap()[..], 0).unwrap()
}

fn page(text: &str) -> Vec<u8> {
    packed(&[("index.html", text)])
}

fn named(archive: BlobId) -> Option<Named> {
    let before = None;
    Some(Open::of(&abi::web::Web { archive, before }))
}

type Archive = (BlobId, Vec<u8>);

/// What the network and the channel hold: an archive never held stays on its way.
#[derive(Clone, Default)]
struct Held {
    archives: Arc<Mutex<Vec<Archive>>>,
    pack: Option<PathBuf>,
    asked: Arc<Notify>,
}

impl Archives for Held {
    async fn voted(&self, archive: BlobId) -> Result<Vec<u8>, String> {
        self.asked.notify_one();
        let held = {
            let archives = self.archives.lock().unwrap();
            let found = archives.iter().find(|(id, _)| *id == archive);
            found.map(|(_, bytes)| bytes.clone())
        };
        match held {
            Some(bytes) => Ok(bytes),
            None => std::future::pending().await,
        }
    }

    fn released(&self) -> String {
        PACK.to_owned()
    }

    async fn pack(&self) -> Result<PathBuf, String> {
        self.asked.notify_one();
        self.pack.clone().ok_or("the channel is not reached".into())
    }
}

fn served(web: &Web) -> (String, String) {
    let Placement::Placed { folder, page } = web.placement() else {
        panic!("no page is served: {:?}", web.placement());
    };
    let text = std::fs::read_to_string(folder.join("index.html")).unwrap();
    (text, page)
}

async fn until_served(web: &Web, named: &str) {
    let mut placements = web.placements();
    let serves = |now: &Placement| match now {
        Placement::Placed { page, .. } => page.contains(named),
        _ => false,
    };
    placements.wait_for(serves).await.unwrap();
}

fn hex(archive: BlobId) -> String {
    abi::hex(archive.digest())
}

fn pack_with(home: &Path, bytes: Option<Vec<u8>>) -> PathBuf {
    let folder = home.join("pack");
    std::fs::create_dir_all(&folder).unwrap();
    if let Some(bytes) = bytes {
        std::fs::write(folder.join(FILE), bytes).unwrap();
    }
    folder
}

#[tokio::test]
async fn a_node_serves_the_vote_and_the_latest_vote_wins_over_one_whose_bytes_never_came() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path());
    let web = Web::start(&workspace, None, None);
    let held = Held::default();
    let hold = |id, bytes| held.archives.lock().unwrap().push((id, bytes));
    hold(archive(1), page("the first page"));
    hold(archive(3), page("the third page"));
    hold(archive(4), b"no archive".to_vec());
    let (vote, voted) = watch::channel(named(archive(1)));
    let follows = tokio::spawn(following(web.clone(), voted, held.clone()));
    until_served(&web, &hex(archive(1))).await;
    assert_eq!(served(&web).0, "the first page");
    held.asked.notified().await;

    vote.send_replace(named(archive(2)));
    held.asked.notified().await;
    assert_eq!(served(&web).0, "the first page");
    vote.send_replace(named(archive(4)));
    held.asked.notified().await;
    vote.send_replace(named(archive(3)));
    until_served(&web, &hex(archive(3))).await;
    assert_eq!(served(&web).0, "the third page");

    drop(vote);
    follows.await.unwrap();
}

#[test]
fn a_state_with_another_vote_is_told_and_one_with_the_same_vote_is_not() {
    let (vote, mut voted) = watch::channel(named(archive(1)));
    told(&vote, named(archive(1)));
    assert!(!voted.has_changed().unwrap());
    told(&vote, named(archive(2)));
    assert!(voted.has_changed().unwrap());
    assert_eq!(*voted.borrow_and_update(), named(archive(2)));
}

#[tokio::test]
async fn with_no_vote_each_start_takes_the_packs_page_and_an_unreached_channel_takes_none_down() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().join("node"));
    std::fs::create_dir_all(workspace.dir()).unwrap();
    for text in ["the first page", "the next page"] {
        let held = Held {
            pack: Some(pack_with(home.path(), Some(page(text)))),
            ..Held::default()
        };
        let web = Web::start(&workspace, None, None);
        let (vote, voted) = watch::channel(None);
        let follows = tokio::spawn(following(web.clone(), voted, held));
        until_served(&web, PACK).await;
        assert_eq!(served(&web).0, text);
        drop(vote);
        follows.await.unwrap();
    }

    let unreached = Held::default();
    let web = Web::start(&workspace, None, None);
    let (vote, voted) = watch::channel(None);
    let follows = tokio::spawn(following(web.clone(), voted, unreached.clone()));
    unreached.asked.notified().await;
    drop(vote);
    follows.await.unwrap();
    let before = "the one this node served before";
    assert_eq!(served(&web), ("the next page".into(), before.into()));
}

#[tokio::test]
async fn a_vote_this_node_cannot_read_is_said_and_never_passes_for_no_vote() {
    let home = tempfile::tempdir().unwrap();
    let web = Web::start(&Workspace::at(home.path()), None, None);
    let (_vote, voted) = watch::channel(Some(Named::carried(vec![9])));
    let _follows = tokio::spawn(following(web.clone(), voted, Held::default()));
    let mut placements = web.placements();
    let failed = |now: &Placement| matches!(now, Placement::Failed { .. });
    let placement = placements.wait_for(failed).await.unwrap().clone();
    let (page, reason) = ("the one the vote names".to_owned(), UNREAD.to_owned());
    assert_eq!(placement, Placement::Failed { page, reason });
}

#[test]
fn a_page_is_said_to_be_on_its_way_before_anything_takes_it() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path());
    let web = Web::start(&workspace, None, None);
    announced(&web, &None, &Held::default());
    let page = PACK.to_owned();
    assert_eq!(web.placement(), Placement::Placing { page });
    let own = tempfile::tempdir().unwrap();
    let web = Web::start(&workspace, Some(own.path()), None);
    let before = web.placement();
    announced(&web, &named(archive(1)), &Held::default());
    assert_eq!(web.placement(), before);
}

#[tokio::test]
async fn a_node_with_its_own_folder_takes_no_vote() {
    let home = tempfile::tempdir().unwrap();
    let own = tempfile::tempdir().unwrap();
    std::fs::write(own.path().join("index.html"), "its own page").unwrap();
    let workspace = Workspace::at(home.path());
    let web = Web::start(&workspace, Some(own.path()), None);
    let (_vote, voted) = watch::channel(named(archive(1)));
    following(web.clone(), voted, Held::default()).await;
    assert_eq!(served(&web).0, "its own page");
}

#[tokio::test]
async fn setup_takes_the_newest_packs_page_and_says_what_a_pack_lacks() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().join("node"));
    std::fs::create_dir_all(workspace.dir()).unwrap();
    let web = Web::start(&workspace, None, None);
    let bare = pack_with(home.path(), None);
    from_pack(web.clone(), PACK.into(), async { Ok(bare) }).await;
    let Placement::Failed { reason, .. } = web.placement() else {
        panic!("a pack with no page places none: {:?}", web.placement());
    };
    assert!(reason.contains(FILE), "{reason}");
    for text in ["the first page", "the second page"] {
        let pack = pack_with(home.path(), Some(page(text)));
        from_pack(web.clone(), PACK.into(), async { Ok(pack) }).await;
        assert_eq!(served(&web).0, text);
    }
}
