use std::sync::{Arc, Mutex};

use abi::BlobId;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use ed25519_dalek::{Signer as _, SigningKey};
use node_home::release::{self, signed::RELEASE_NS};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use super::{Fetch, Online, PACKED, RELEASE};
use crate::catalog::Shelf;
use crate::wire::{CORE_KIND, CatalogAsk};

const FOUNDING: &str = "network = \"n\"\ntime = 0\nepoch_length = 4\nblock_time_ms = 1000\n\
     [[validators]]\nkey = \"00\"\n\
     [[programs]]\nid = \"chat\"\ncode = \"chat.wasm\"\nroles = [\"chat\"]\n";

const CATALOG: &str = "[[programs]]\nid = \"chat\"\ncode = \"chat.wasm\"\nroles = [\"chat\"]\n\
     title = \"Chat\"\nsummary = \"s\"\n";

#[derive(Default)]
struct Channel {
    files: Mutex<Vec<(String, Vec<u8>)>>,
    asked: Mutex<Vec<String>>,
    stalls: Mutex<Option<String>>,
    stalled: Notify,
    resumes: Notify,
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

fn signer() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

fn signed(signer: &SigningKey, namespace: &[u8], manifest: &str) -> Vec<u8> {
    let signature = signer.sign(&[namespace, manifest.as_bytes()].concat());
    let signature = hex::encode(signature.to_bytes());
    let file = serde_json::json!({ "manifest": manifest, "signature": signature });
    file.to_string().into_bytes()
}

fn publish(served: &Served, release: Vec<u8>) {
    let mut files = served.files.lock().unwrap();
    files.retain(|(file, _)| file != RELEASE);
    files.push((RELEASE.to_owned(), release));
}

fn release(served: &Served, name: &str, packed: Vec<u8>) {
    let manifest = format!("{{\"commit\": \"c\", \"pack\": \"{name}\"}}");
    publish(served, signed(&signer(), RELEASE_NS, &manifest));
    let mut files = served.files.lock().unwrap();
    files.push((name.to_owned(), packed));
}

async fn serve(
    State(served): State<Served>,
    Path(file): Path<String>,
) -> Result<Vec<u8>, StatusCode> {
    served.asked.lock().unwrap().push(file.clone());
    let stalls = served.stalls.lock().unwrap().as_deref() == Some(file.as_str());
    if stalls {
        served.stalled.notify_one();
        served.resumes.notified().await;
    }
    let files = served.files.lock().unwrap();
    let found = files.iter().find(|(name, _)| *name == file);
    found
        .map(|(_, bytes)| bytes.clone())
        .ok_or(StatusCode::NOT_FOUND)
}

fn at(url: &str) -> release::Channel {
    let release_key = hex::encode(signer().verifying_key().as_bytes());
    release::Channel::new(url, &release_key)
}

fn unread() -> release::Channel {
    at("http://unused")
}

fn channel(served: &Served) -> release::Channel {
    let routes = Router::new()
        .route("/{*file}", get(serve))
        .with_state(served.clone());
    at("http://channel/").by(node_client::sim::way(routes))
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
    let online = Online::new(channel(&served), workspace.path());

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
async fn a_release_says_who_introduces_a_computer_before_any_pack_is_fetched() {
    let served = Served::default();
    let named = |coordinators: &str| {
        let manifest = serde_json::json!({ "pack": "programs-00.tar.zst" });
        let mut manifest = manifest.as_object().unwrap().clone();
        manifest.extend(
            (!coordinators.is_empty()).then(|| ("coordinators".into(), coordinators.into())),
        );
        let manifest = serde_json::Value::from(manifest).to_string();
        publish(&served, signed(&signer(), RELEASE_NS, &manifest));
    };
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served), workspace.path());
    assert!(online.coordinators().await.is_err(), "nothing is out yet");
    named("sequence = 3\n\n[[list]]\nkey = \"07\"\nat = \"meets.example:9100\"\n");
    let listed = online.coordinators().await.unwrap();
    assert_eq!((listed.sequence, listed.list.len()), (3, 1));
    assert_eq!(listed.list[0].at, "meets.example:9100");
    named("[[list]]\nkey = 7\n");
    let refused = online.coordinators().await.unwrap_err();
    assert!(refused.sentence.contains("line 2"), "{}", refused.sentence);
    named("");
    assert!(
        online.coordinators().await.unwrap().list.is_empty(),
        "a release from before it"
    );
    assert_eq!(*served.asked.lock().unwrap(), [RELEASE; 4]);
}

#[tokio::test]
async fn a_founding_reads_the_folder_of_the_pack_the_channel_names_now() {
    let served = Served::default();
    let first = pack("code of chat 1");
    release(&served, &named(&first), first);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served), workspace.path());
    let founds = online.newest().await.unwrap();
    let code = crate::pack::read(&founds.folder().join("chat.wasm")).unwrap();
    assert_eq!(code, b"code of chat 1");

    let second = pack("code of chat 2");
    release(&served, &named(&second), second);
    let founds = online.newest().await.unwrap();
    let code = crate::pack::read(&founds.folder().join("chat.wasm")).unwrap();
    assert_eq!(code, b"code of chat 2");
}

#[tokio::test]
async fn a_put_before_any_listing_reads_the_channel() {
    let served = Served::default();
    let only = pack("code of chat");
    release(&served, &named(&only), only);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served), workspace.path());
    let shelf = online.listed().await.unwrap();
    assert_eq!(offered_code(&shelf), code_id("code of chat"));
}

#[tokio::test]
async fn a_pack_whose_bytes_are_not_the_sha256_its_name_names_is_refused() {
    let served = Served::default();
    let named_one = pack("code of chat");
    release(&served, &named(&named_one), pack("other code"));
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served), workspace.path());
    let refusal = online.newest().await.err().unwrap();
    assert_eq!(refusal.reason, abi::reason::NOT_FOUND);
    assert!(refusal.sentence.contains("sha256"), "{}", refusal.sentence);
}

#[tokio::test]
async fn a_release_the_release_key_did_not_sign_as_a_node_release_offers_no_pack() {
    let served = Served::default();
    let packed = pack("code of chat");
    let name = named(&packed);
    let manifest = format!("{{\"pack\": \"{name}\"}}");
    release(&served, &name, packed);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served), workspace.path());
    let stranger = SigningKey::from_bytes(&[8; 32]);
    let genuine = signed(&signer(), RELEASE_NS, "{\"pack\": \"another\"}");
    let mut swapped: serde_json::Value = serde_json::from_slice(&genuine).unwrap();
    swapped["manifest"] = manifest.clone().into();
    for unsigned in [
        manifest.clone().into_bytes(),
        signed(&stranger, RELEASE_NS, &manifest),
        signed(&signer(), b"ducktape:app-release", &manifest),
        swapped.to_string().into_bytes(),
    ] {
        publish(&served, unsigned);
        assert!(online.newest().await.is_err());
        assert!(!workspace.path().join("apps").exists());
    }
}

#[tokio::test]
async fn a_channel_naming_a_pack_by_no_sha256_or_naming_none_is_refused() {
    let served = Served::default();
    release(&served, "programs.tar.zst", pack("code of chat"));
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served), workspace.path());
    let unnamed = online.newest().await.err().unwrap();
    assert!(
        unnamed.sentence.contains("programs.tar.zst"),
        "{}",
        unnamed.sentence
    );

    served.files.lock().unwrap().clear();
    let unpublished = online.newest().await.err().unwrap();
    assert!(
        unpublished.sentence.contains(RELEASE),
        "{}",
        unpublished.sentence
    );
}

#[tokio::test]
async fn why_the_channel_or_its_pack_is_unread_names_the_address_once() {
    let served = Served::default();
    let at = channel(&served);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(at.clone(), workspace.path());
    let no_release = online.newest().await.err().unwrap().sentence;

    let unheld = named(&pack("code of chat"));
    release(&served, &unheld, Vec::new());
    served
        .files
        .lock()
        .unwrap()
        .retain(|(file, _)| *file != unheld);
    let no_pack = online.newest().await.err().unwrap().sentence;
    assert!(no_pack.contains(&unheld), "{no_pack}");

    for why in [no_release, no_pack] {
        assert!(why.contains("refused"), "{why}");
        assert_eq!(why.matches(at.at()).count(), 1, "{why}");
    }
}

#[tokio::test]
async fn an_unread_channel_answers_the_pack_already_held_in_memory_or_on_disk() {
    let served = Served::default();
    let only = pack("code of chat");
    release(&served, &named(&only), only);
    let workspace = tempfile::tempdir().unwrap();
    let at = channel(&served);
    let online = Online::new(at.clone(), workspace.path());
    let listed = online.newest().await.unwrap();

    served.files.lock().unwrap().clear();
    assert!(Arc::ptr_eq(&online.newest().await.unwrap(), &listed));
    let restarted = Online::new(at, workspace.path());
    let held = restarted.newest().await.unwrap();
    assert_eq!(offered_code(&held), code_id("code of chat"));
}

#[tokio::test]
async fn a_stalled_download_holds_up_no_other_listing_put_or_later_release() {
    let served = Served::default();
    let first = pack("code of chat 1");
    release(&served, &named(&first), first);
    let workspace = tempfile::tempdir().unwrap();
    let online = Arc::new(Online::new(channel(&served), workspace.path()));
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

/// A channel whose newest pack is `code`'s, asked for its release by one who stalls there.
async fn stalled_at_the_release(
    code: &str,
    workspace: &std::path::Path,
) -> (Served, Online, tokio::task::JoinHandle<Arc<Shelf>>) {
    let served = Served::default();
    let packed = pack(code);
    release(&served, &named(&packed), packed);
    let online = Online::new(channel(&served), workspace);
    *served.stalls.lock().unwrap() = Some(RELEASE.to_owned());
    let reading = online.clone();
    let reading = tokio::spawn(async move { reading.newest().await.unwrap() });
    served.stalled.notified().await;
    *served.stalls.lock().unwrap() = None;
    (served, online, reading)
}

#[tokio::test]
async fn however_many_ask_meanwhile_the_channel_is_read_and_the_pack_downloaded_once() {
    let workspace = tempfile::tempdir().unwrap();
    let (served, online, reading) = stalled_at_the_release("code of chat", workspace.path()).await;
    let asking = (0..8).map(|_| online.newest());
    let mut asking = std::pin::pin!(futures::future::join_all(asking));
    assert!(futures::FutureExt::now_or_never(&mut asking).is_none());

    served.resumes.notify_one();
    let first = reading.await.unwrap();
    for listed in asking.await {
        assert!(Arc::ptr_eq(&listed.unwrap(), &first));
    }
    let asked = served.asked.lock().unwrap();
    let reads = asked.iter().filter(|file| *file == RELEASE).count();
    assert_eq!((reads, asked.len() - reads), (1, 1));
}

#[tokio::test]
async fn whoever_began_a_read_and_gives_up_leaves_it_to_those_who_still_wait() {
    let workspace = tempfile::tempdir().unwrap();
    let (served, online, reading) = stalled_at_the_release("code of chat", workspace.path()).await;
    let mut waiting = std::pin::pin!(online.newest());
    assert!(futures::FutureExt::now_or_never(&mut waiting).is_none());
    reading.abort();
    assert!(reading.await.is_err());
    served.resumes.notify_one();
    let listed = waiting.await.unwrap();
    assert_eq!(offered_code(&listed), code_id("code of chat"));
}

fn sum_of(name: &str) -> String {
    name["programs-".len()..name.len() - ".tar.zst".len()].to_owned()
}

fn placed_in(dir: &std::path::Path, code: &str) -> (String, String) {
    let packed = pack(code);
    let name = named(&packed);
    let sum = sum_of(&name);
    let part = dir.join(format!("{sum}.part9"));
    let folder = dir.join(format!("{sum}{PACKED}"));
    super::unpack(&packed, &sum, &part, &folder).unwrap();
    (name, sum)
}

/// Places a pack as an earlier core does: its codes plain, in the folder its sha256 names.
fn placed_plain_in(dir: &std::path::Path, code: &str) -> (String, std::path::PathBuf) {
    let packed = pack(code);
    let name = named(&packed);
    let sum = sum_of(&name);
    let folder = dir.join(&sum);
    let part = dir.join(format!("{sum}.part9"));
    crate::archive::unpack_once(&packed, &sum, &part, &folder, |_| Ok(())).unwrap();
    std::fs::write(dir.join("current"), &sum).unwrap();
    (name, folder)
}

fn founds_from(home: &std::path::Path, folder: &std::path::Path) {
    let folder = folder.canonicalize().unwrap();
    let earlier = include_str!("../../founder/chain/layout_1/found_unmarked.hex");
    let earlier = hex::decode(earlier.trim()).unwrap();
    let pack = abi::encode(&"pack".to_owned());
    let found = earlier.strip_suffix(pack.as_slice()).unwrap();
    let saved = [found, &abi::encode(&folder.display().to_string())].concat();
    std::fs::write(home.join("open-founding"), saved).unwrap();
}

#[tokio::test]
async fn a_pack_keeps_its_codes_packed_and_puts_them_whole() {
    let served = Served::default();
    let code = "code of chat ".repeat(1000);
    let packed = pack(&code);
    release(&served, &named(&packed), packed);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(channel(&served), workspace.path());
    let shelf = online.newest().await.unwrap();
    assert_eq!(offered_code(&shelf), code_id(&code));
    assert!(!shelf.folder().join("chat.wasm").exists());
    let kept = shelf.folder().join("chat.wasm.zst").metadata().unwrap();
    assert!(kept.len() < code.len() as u64 / 3);
    let framed = blob::frame(host::CODE_KIND, code.as_bytes()).unwrap();
    let entry = blob::contract::Entry::of(&framed).unwrap();
    assert_eq!(shelf.framed_for(&[entry]).unwrap(), framed);
}

#[tokio::test]
async fn a_pack_an_earlier_core_left_plain_is_packed_once_and_read_with_no_channel() {
    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path().join("apps");
    let (_, plain) = placed_plain_in(&dir, "code of chat");
    let nothing = channel(&Served::default());
    for _ in 0..2 {
        let online = Online::new(nothing.clone(), workspace.path());
        online.settled().await;
        let held = online.newest().await.unwrap();
        assert_eq!(offered_code(&held), code_id("code of chat"));
        assert!(held.folder().join("chat.wasm.zst").is_file());
        assert!(!plain.exists());
    }
}

#[tokio::test]
async fn a_pack_an_open_founding_reads_stays_as_it_is_until_the_founding_ends() {
    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path().join("apps");
    let (_, plain) = placed_plain_in(&dir, "code of chat");
    founds_from(workspace.path(), &plain);
    let nothing = channel(&Served::default());
    let online = Online::new(nothing, workspace.path());
    let held = online.newest().await.unwrap();
    assert_eq!(held.folder(), plain);
    assert!(plain.join("chat.wasm").is_file());
    let home = crate::Workspace::at(workspace.path());
    home.forget_founding().unwrap();
    Online::new(unread(), workspace.path()).settled().await;
    assert!(!plain.exists());
}

#[test]
fn a_pack_the_channel_moved_past_is_not_installed_and_the_kept_pack_stays_whole() {
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(unread(), workspace.path());
    let dir = workspace.path().join("apps");
    let (old, old_sum) = placed_in(&dir, "code of chat 2");
    let (new, new_sum) = placed_in(&dir, "code of chat 3");

    *online.0.named.lock().unwrap() = Some(new.clone());
    let installed = online.0.install(new, new_sum.clone()).unwrap();
    assert_eq!(offered_code(&installed), code_id("code of chat 3"));
    let late = online.0.install(old, old_sum.clone()).unwrap();
    assert!(Arc::ptr_eq(&late, &installed));
    let folder = |sum: &str| dir.join(format!("{sum}{PACKED}"));
    assert!(folder(&new_sum).join("chat.wasm.zst").is_file());
    assert!(!folder(&old_sum).exists());
    let current = std::fs::read_to_string(dir.join("current")).unwrap();
    assert_eq!(current, new_sum);
}

#[test]
fn an_unpack_of_a_pack_already_whole_drops_its_own_part_and_keeps_the_folder() {
    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path();
    let packed = pack("code of chat");
    let folder = dir.join("sum");
    let unpack = |part: &str| {
        let part = dir.join(part);
        crate::archive::unpack_once(&packed, "sum", &part, &folder, |_| Ok(())).unwrap();
    };
    unpack("sum.part0");
    std::fs::write(folder.join("first"), "").unwrap();
    unpack("sum.part1");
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
    let _online = Online::new(unread(), workspace.path());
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
    let online = Arc::new(Online::new(channel(&served), workspace.path()));
    let fetch = online.fetch();
    let stalling = online.clone();
    let stalled = tokio::spawn(async move { stalling.newest().await });
    served.stalled.notified().await;
    assert_eq!(*fetch.borrow(), Fetch::Downloading { got: 0, of: None });

    served.resumes.notify_one();
    stalled.await.unwrap().unwrap();
    assert_eq!(*fetch.borrow(), Fetch::Unpacking);
}

#[test]
fn a_catalog_change_keeps_the_pack_named_by_an_open_founding() {
    let home = tempfile::tempdir().unwrap();
    let workspace = crate::Workspace::at(home.path());
    let online = Online::new(unread(), home.path());
    let dir = home.path().join("apps");
    let (_, old_sum) = placed_in(&dir, "original");
    let folder = dir.join(format!("{old_sum}{PACKED}"));
    founds_from(home.path(), &folder);
    let (pack, sum) = placed_in(&dir, "next");
    *online.0.named.lock().unwrap() = Some(pack.clone());
    online.0.install(pack, sum).unwrap();
    assert!(folder.join("chat.wasm.zst").is_file());
    workspace.forget_founding().unwrap();
    let (pack, sum) = placed_in(&dir, "later");
    *online.0.named.lock().unwrap() = Some(pack.clone());
    online.0.install(pack, sum).unwrap();
    assert!(!folder.exists());
}

const BUILT: u64 = 9;

async fn held_none(blobs: Vec<BlobId>) -> Result<Vec<bool>, abi::Refusal> {
    Ok(vec![false; blobs.len()])
}

async fn held_all(blobs: Vec<BlobId>) -> Result<Vec<bool>, abi::Refusal> {
    Ok(vec![true; blobs.len()])
}

async fn put_from_disk(online: &Online, asked: &[blob::contract::Entry]) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;
    let mut framed = online.framed_core(asked).await.ok()?;
    let mut bytes = Vec::new();
    framed.read_to_end(&mut bytes).await.unwrap();
    Some(bytes)
}

fn published_core(served: &Served, url: &str, halo_blob: Option<&str>) -> (BlobId, BlobId) {
    published_core_signed(&signer(), served, url, halo_blob)
}

fn published_core_signed(
    signer: &SigningKey,
    served: &Served,
    url: &str,
    halo_blob: Option<&str>,
) -> (BlobId, BlobId) {
    let kept = |bytes: &[u8]| {
        let framed = blob::frame(CORE_KIND, bytes).unwrap();
        blob::contract::Entry::of(&framed).unwrap()
    };
    let (node, halo) = (b"a node".as_slice(), b"a halo".as_slice());
    let named = |file: &str, bytes: &[u8], blob: Option<String>| {
        let sha256 = hex::encode(Sha256::digest(bytes));
        let url = format!("{url}/{file}");
        serde_json::json!({ "url": url, "sha256": sha256, "size": bytes.len(), "blob": blob })
    };
    let (kept_node, kept_halo) = (kept(node).id, kept(halo).id);
    let node_blob = hex::encode(kept_node.digest());
    let halo_blob = halo_blob.map(str::to_owned);
    let manifest = serde_json::json!({
        "pack": "p",
        "commit": "0a".repeat(20),
        "time": BUILT,
        "binaries": { "linux-x86_64": named("node", node, Some(node_blob)) },
        "halo": { "linux-x86_64": named("halo", halo, halo_blob) },
        "source": {
            "repository": "duck://net/forge/core",
            "executes": 12,
            "inputs": { "DUCKTAPE_PUBLISHED": "ab" },
        },
    });
    publish(served, signed(signer, RELEASE_NS, &manifest.to_string()));
    let mut files = served.files.lock().unwrap();
    files.push(("node".to_owned(), node.to_vec()));
    files.push(("halo".to_owned(), b"another halo".to_vec()));
    (kept_node, kept_halo)
}

#[tokio::test]
async fn the_channels_core_is_offered_as_blobs_and_put_from_what_was_taken() {
    let served = Served::default();
    let at = channel(&served);
    let halo = blob::frame(CORE_KIND, b"a halo").unwrap();
    let halo = blob::contract::Entry::of(&halo).unwrap();
    let named = hex::encode(halo.id.digest());
    let (node, _) = published_core(&served, at.at(), Some(&named));
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(at, workspace.path());

    let offer = online.core(&[], Some(BUILT), held_none).await.unwrap();
    assert_eq!(offer.commit, Some(BlobId::Sha1([10; 20])));
    let offered = offer.platforms;
    for built in [Some(BUILT + 1), None] {
        let back = online.core(&[], built, held_none).await.unwrap();
        assert!(back.platforms.is_empty(), "{built:?}");
    }
    let source = online.core_source().await.unwrap().unwrap();
    assert_eq!(Some(source.commit), offer.commit);
    assert_eq!(source.repository, "duck://net/forge/core");
    assert_eq!(source.executes, 12);
    let read = abi::protocol::Input {
        name: "DUCKTAPE_PUBLISHED".to_owned(),
        value: "ab".to_owned(),
    };
    assert_eq!(source.inputs, vec![read]);
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].name, "linux-x86_64");
    assert_eq!((offered[0].node.blob, offered[0].node.len), (node, 6));
    assert_eq!((offered[0].halo.blob, offered[0].halo.len), (halo.id, 6));
    let framed = blob::frame(CORE_KIND, b"a node").unwrap();
    let asked = [blob::contract::Entry::of(&framed).unwrap()];
    assert_eq!(put_from_disk(&online, &asked).await, None);

    online.core(&[node], Some(BUILT), held_none).await.unwrap();
    assert_eq!(put_from_disk(&online, &asked).await, Some(framed));

    let moved_on = online
        .core(&[code_id("no binary")], Some(BUILT), held_none)
        .await
        .err()
        .unwrap();
    assert_eq!(
        moved_on.sentence,
        "the release channel offers another version by now: check again"
    );
    let swapped = online
        .core(&[halo.id], Some(BUILT), held_none)
        .await
        .err()
        .unwrap();
    assert!(swapped.sentence.contains("sha256"), "{}", swapped.sentence);
}

#[tokio::test]
async fn a_core_the_release_key_did_not_sign_is_neither_offered_nor_put() {
    let served = Served::default();
    let at = channel(&served);
    let stranger = SigningKey::from_bytes(&[8; 32]);
    let (node, _) = published_core_signed(&stranger, &served, at.at(), None);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(at, workspace.path());
    for take in [Vec::new(), vec![node]] {
        assert!(online.core(&take, Some(BUILT), held_none).await.is_err());
    }
    assert!(online.core_source().await.is_err());
    let framed = blob::frame(CORE_KIND, b"a node").unwrap();
    let asked = [blob::contract::Entry::of(&framed).unwrap()];
    assert_eq!(put_from_disk(&online, &asked).await, None);
}

#[tokio::test]
async fn a_release_that_names_no_blob_for_a_binary_offers_no_core_for_its_platform() {
    let served = Served::default();
    let at = channel(&served);
    published_core(&served, at.at(), None);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(at, workspace.path());
    assert!(
        online
            .core(&[], Some(BUILT), held_none)
            .await
            .unwrap()
            .platforms
            .is_empty()
    );
}

#[tokio::test]
async fn a_node_keeps_only_what_the_channel_names_now_and_the_network_does_not_hold() {
    let served = Served::default();
    let at = channel(&served);
    let (node, _) = published_core(&served, at.at(), None);
    let workspace = tempfile::tempdir().unwrap();
    let online = Online::new(at, workspace.path());
    let framed = blob::frame(CORE_KIND, b"a node").unwrap();
    let asked = [blob::contract::Entry::of(&framed).unwrap()];

    online.core(&[node], Some(BUILT), held_none).await.unwrap();
    online.core(&[], Some(BUILT), held_none).await.unwrap();
    assert!(put_from_disk(&online, &asked).await.is_some());

    online.core(&[node], Some(BUILT), held_all).await.unwrap();
    assert_eq!(
        put_from_disk(&online, &asked).await,
        None,
        "the network holds it"
    );

    online.core(&[node], Some(BUILT), held_none).await.unwrap();
    release(&served, "p", Vec::new());
    online.core(&[], Some(BUILT), held_none).await.unwrap();
    assert_eq!(
        put_from_disk(&online, &asked).await,
        None,
        "the channel moved past it"
    );
}
