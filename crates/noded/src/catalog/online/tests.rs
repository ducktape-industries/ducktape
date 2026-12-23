use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use super::{Fetch, Online};
use crate::catalog::Shelf;
use crate::wire::CatalogAsk;

const FOUNDING: &str = "network = \"n\"\ntime = 0\nepoch_length = 4\nblock_time_ms = 1000\n\
     [[validators]]\nkey = \"00\"\n\
     [[programs]]\nid = \"chat\"\ncode = \"chat.wasm\"\nroles = [\"chat\"]\n";

const CATALOG: &str = "[[programs]]\nid = \"chat\"\ncode = \"chat.wasm\"\nroles = [\"chat\"]\n\
     title = \"Chat\"\nsummary = \"s\"\n";

#[derive(Default)]
struct Channel {
    files: Mutex<Vec<(String, Vec<u8>)>>,
    stalls: Mutex<Option<String>>,
    stalled: Notify,
}

type Served = Arc<Channel>;

fn pack(code: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("founding.toml"), FOUNDING).unwrap();
    std::fs::write(dir.path().join("catalog.toml"), CATALOG).unwrap();
    std::fs::write(dir.path().join("chat.wasm"), code).unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    tar.append_dir_all(".", dir.path()).unwrap();
    zstd::encode_all(tar.into_inner().unwrap().as_slice(), 0).unwrap()
}

fn named(packed: &[u8]) -> String {
    format!("programs-{}.tar.zst", hex::encode(Sha256::digest(packed)))
}

fn release(served: &Served, name: &str, packed: Vec<u8>) {
    let json = format!("{{\"commit\": \"c\", \"pack\": \"{name}\"}}");
    let mut files = served.files.lock().unwrap();
    files.retain(|(file, _)| file != "release.json");
    files.push(("release.json".to_owned(), json.into_bytes()));
    files.push((name.to_owned(), packed));
}

async fn serve(
    State(served): State<Served>,
    Path(file): Path<String>,
) -> Result<Vec<u8>, StatusCode> {
    let stalls = served.stalls.lock().unwrap().as_deref() == Some(file.as_str());
    if stalls {
        served.stalled.notify_one();
        std::future::pending::<()>().await;
    }
    let files = served.files.lock().unwrap();
    let found = files.iter().find(|(name, _)| *name == file);
    found
        .map(|(_, bytes)| bytes.clone())
        .ok_or(StatusCode::NOT_FOUND)
}

async fn channel(served: &Served) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let routes = Router::new()
        .route("/{*file}", get(serve))
        .with_state(served.clone());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    format!("http://{at}/")
}

fn code_id(code: &str) -> abi::BlobId {
    let framed = blob::frame(host::CODE_KIND, code.as_bytes()).unwrap();
    blob::contract::Entry::of(&framed).unwrap().id
}

fn offered_code(shelf: &Shelf) -> abi::BlobId {
    let page = shelf
        .page(&CatalogAsk {
            after: None,
            limit: 10,
        })
        .unwrap();
    page.offered[0].code
}

#[tokio::test]
async fn the_release_the_channel_names_is_offered_and_a_newer_one_replaces_it_when_listed_again() {
    let served = Served::default();
    let first = pack("code of chat 1");
    release(&served, &named(&first), first);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served).await, workspace.path());

    let listed = online.newest().await.unwrap();
    assert_eq!(offered_code(&listed), code_id("code of chat 1"));
    assert!(Arc::ptr_eq(&online.listed().await.unwrap(), &listed));
    assert!(Arc::ptr_eq(&online.newest().await.unwrap(), &listed));

    let second = pack("code of chat 2");
    release(&served, &named(&second), second);
    assert!(Arc::ptr_eq(&online.listed().await.unwrap(), &listed));
    let newer = online.newest().await.unwrap();
    assert_eq!(offered_code(&newer), code_id("code of chat 2"));
    assert!(Arc::ptr_eq(&online.listed().await.unwrap(), &newer));
}

#[tokio::test]
async fn a_founding_reads_the_folder_of_the_pack_the_channel_names_now() {
    let served = Served::default();
    let first = pack("code of chat 1");
    release(&served, &named(&first), first);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served).await, workspace.path());
    let founds = online.newest().await.unwrap();
    let code = std::fs::read(founds.folder().join("chat.wasm")).unwrap();
    assert_eq!(code, b"code of chat 1");

    let second = pack("code of chat 2");
    release(&served, &named(&second), second);
    let founds = online.newest().await.unwrap();
    let code = std::fs::read(founds.folder().join("chat.wasm")).unwrap();
    assert_eq!(code, b"code of chat 2");
}

#[tokio::test]
async fn a_put_before_any_listing_reads_the_channel() {
    let served = Served::default();
    let only = pack("code of chat");
    release(&served, &named(&only), only);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served).await, workspace.path());
    let shelf = online.listed().await.unwrap();
    assert_eq!(offered_code(&shelf), code_id("code of chat"));
}

#[tokio::test]
async fn a_pack_whose_bytes_are_not_the_sha256_its_name_names_is_refused() {
    let served = Served::default();
    let named_one = pack("code of chat");
    release(&served, &named(&named_one), pack("other code"));
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served).await, workspace.path());
    let refusal = online.newest().await.err().unwrap();
    assert_eq!(refusal.reason, abi::reason::NOT_FOUND);
    assert!(refusal.sentence.contains("sha256"), "{}", refusal.sentence);
}

#[tokio::test]
async fn a_channel_naming_a_pack_by_no_sha256_or_naming_none_is_refused() {
    let served = Served::default();
    release(&served, "programs.tar.zst", pack("code of chat"));
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served).await, workspace.path());
    let unnamed = online.newest().await.err().unwrap();
    assert!(
        unnamed.sentence.contains("programs.tar.zst"),
        "{}",
        unnamed.sentence
    );

    served.files.lock().unwrap().clear();
    let unpublished = online.newest().await.err().unwrap();
    assert!(
        unpublished.sentence.contains("release.json"),
        "{}",
        unpublished.sentence
    );
}

#[tokio::test]
async fn an_unread_channel_answers_the_pack_already_held_in_memory_or_on_disk() {
    let served = Served::default();
    let only = pack("code of chat");
    release(&served, &named(&only), only);
    let workspace = tempfile::tempdir().unwrap();
    let url = channel(&served).await;
    let online = Online::new(url.clone(), workspace.path());
    let listed = online.newest().await.unwrap();

    served.files.lock().unwrap().clear();
    assert!(Arc::ptr_eq(&online.newest().await.unwrap(), &listed));
    let restarted = Online::new(url, workspace.path());
    let held = restarted.newest().await.unwrap();
    assert_eq!(offered_code(&held), code_id("code of chat"));
}

#[tokio::test]
async fn a_stalled_download_holds_up_no_other_listing_put_or_later_release() {
    let served = Served::default();
    let first = pack("code of chat 1");
    release(&served, &named(&first), first);
    let workspace = tempfile::tempdir().unwrap();
    let online = Arc::new(Online::new(channel(&served).await, workspace.path()));
    let listed = online.newest().await.unwrap();

    let stalled = pack("code of chat 2");
    let stalls = named(&stalled);
    *served.stalls.lock().unwrap() = Some(stalls.clone());
    release(&served, &stalls, stalled);
    let stalling = online.clone();
    let _stalled = tokio::spawn(async move { stalling.newest().await });
    served.stalled.notified().await;

    assert!(Arc::ptr_eq(&online.listed().await.unwrap(), &listed));
    let third = pack("code of chat 3");
    release(&served, &named(&third), third);
    let newer = online.newest().await.unwrap();
    assert_eq!(offered_code(&newer), code_id("code of chat 3"));
}

fn placed_in(dir: &std::path::Path, code: &str) -> (String, String) {
    let packed = pack(code);
    let name = named(&packed);
    let sum = name["programs-".len()..name.len() - ".tar.zst".len()].to_owned();
    let part = dir.join(format!("{sum}.part9"));
    crate::archive::unpack_once(&packed, &sum, &part, &dir.join(&sum)).unwrap();
    (name, sum)
}

#[test]
fn a_pack_the_channel_moved_past_is_not_installed_and_the_kept_pack_stays_whole() {
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new("http://unused".to_owned(), workspace.path());
    let dir = workspace.path().join("apps");
    let (old, old_sum) = placed_in(&dir, "code of chat 2");
    let (new, new_sum) = placed_in(&dir, "code of chat 3");

    *online.0.named.lock().unwrap() = Some(new.clone());
    let installed = online.0.install(new, new_sum.clone()).unwrap();
    assert_eq!(offered_code(&installed), code_id("code of chat 3"));
    let late = online.0.install(old, old_sum.clone()).unwrap();
    assert!(Arc::ptr_eq(&late, &installed));
    assert!(dir.join(&new_sum).join("chat.wasm").is_file());
    assert!(!dir.join(&old_sum).exists());
    let current = std::fs::read_to_string(dir.join("current")).unwrap();
    assert_eq!(current, new_sum);
}

#[test]
fn an_unpack_of_a_pack_already_whole_drops_its_own_part_and_keeps_the_folder() {
    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path();
    let packed = pack("code of chat");
    let folder = dir.join("sum");
    crate::archive::unpack_once(&packed, "sum", &dir.join("sum.part0"), &folder).unwrap();
    std::fs::write(folder.join("first"), "").unwrap();
    crate::archive::unpack_once(&packed, "sum", &dir.join("sum.part1"), &folder).unwrap();
    assert!(folder.join("first").is_file());
    assert!(folder.join("chat.wasm").is_file());
    assert!(!dir.join("sum.part0").exists());
    assert!(!dir.join("sum.part1").exists());
}

#[test]
fn parts_left_by_an_earlier_start_are_swept_as_the_catalog_opens() {
    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path().join("apps");
    std::fs::create_dir_all(dir.join("abc.part3")).unwrap();
    std::fs::write(dir.join("current.part4"), "abc").unwrap();
    std::fs::create_dir_all(dir.join("abc")).unwrap();
    let _online = Online::new("http://unused".to_owned(), workspace.path());
    assert!(!dir.join("abc.part3").exists());
    assert!(!dir.join("current.part4").exists());
    assert!(dir.join("abc").exists());
}

#[tokio::test]
async fn a_fetch_tells_what_it_does_until_the_pack_is_unpacked() {
    let served = Served::default();
    let packed = pack("code of chat 1");
    let stalls = named(&packed);
    *served.stalls.lock().unwrap() = Some(stalls.clone());
    release(&served, &stalls, packed);
    let workspace = tempfile::tempdir().unwrap();
    let online = Arc::new(Online::new(channel(&served).await, workspace.path()));
    let fetch = online.fetch();
    let stalling = online.clone();
    let _stalled = tokio::spawn(async move { stalling.newest().await });
    served.stalled.notified().await;
    assert_eq!(*fetch.borrow(), Fetch::Downloading { got: 0, of: None });

    *served.stalls.lock().unwrap() = None;
    online.newest().await.unwrap();
    assert_eq!(*fetch.borrow(), Fetch::Unpacking);
}

#[test]
fn a_catalog_change_keeps_the_pack_named_by_an_open_founding() {
    let home = tempfile::tempdir().unwrap();
    let workspace = crate::Workspace::at(home.path());
    let online = Online::new("http://unused".into(), home.path());
    let dir = home.path().join("apps");
    let (_, old_sum) = placed_in(&dir, "original");
    let folder = dir.join(old_sum).canonicalize().unwrap();
    let earlier = include_str!("../../founder/chain/layout_1/found_unmarked.hex");
    let earlier = hex::decode(earlier.trim()).unwrap();
    let pack = abi::encode(&"pack".to_owned());
    let found = earlier.strip_suffix(pack.as_slice()).unwrap();
    let saved = [found, &abi::encode(&folder.display().to_string())].concat();
    std::fs::write(home.path().join("open-founding"), saved).unwrap();
    let (pack, sum) = placed_in(&dir, "next");
    *online.0.named.lock().unwrap() = Some(pack.clone());
    online.0.install(pack, sum).unwrap();
    assert!(folder.join("chat.wasm").is_file());
    workspace.forget_founding().unwrap();
    let (pack, sum) = placed_in(&dir, "later");
    *online.0.named.lock().unwrap() = Some(pack.clone());
    online.0.install(pack, sum).unwrap();
    assert!(!folder.exists());
}
