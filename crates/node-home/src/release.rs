//! The releases a channel publishes, for whoever puts one on this computer: the channel's `release.signed.json`, which
//! the publisher's release key signs, names each platform's programs by sha256. A program goes whole into a folder,
//! with the signed file it came of beside it, and is exchanged there for a later release alone.
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::BlobId;
use node_client::{Tcp, Way};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::{Error, On as _, adopted, archive, whole};

pub mod signed;

pub const FILE: &str = "release.signed.json";
pub const DUCKTAPE: &str = "ducktape";
const FOUND: &str = "ducktape-found";
const HALO: &str = "halo";
/// The names git runs ducktape by: a `duck://` remote's helper, and the command `git duck`.
const GIT_NAMES: [&str; 2] = ["git-remote-duck", "git-duck"];
const PUBLISHER: &str = "https://dl.ducktape.industries";
const RELEASE_KEY: &str = "3721171804411e59328178ff23468bd7573b9c15c8dbaf6312b546112773da87";
const READ_AT_ONCE: usize = 1 << 16;

fn published() -> String {
    match option_env!("DUCKTAPE_PUBLISHED") {
        Some(published) => published.to_owned(),
        None => format!("{PUBLISHER}/ducktape"),
    }
}

fn release_key() -> &'static str {
    option_env!("DUCKTAPE_RELEASE_KEY").unwrap_or(RELEASE_KEY)
}

/// Where a publisher puts its releases, and the key that signs them or handed over to the one that does.
#[derive(Clone, Debug)]
pub struct Channel {
    at: String,
    key: String,
    way: Arc<dyn Way>,
}

/// A channel's file as it was read, and the text its publisher signed.
pub struct Signed {
    pub file: Vec<u8>,
    pub manifest: String,
}

/// Why a release, or a program of it, is not on this computer.
#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("{url}: {said}")]
    Unreached { url: String, said: String },
    #[error("{url}: does not read: {said}")]
    Unsigned { url: String, said: String },
    #[error("{url} names no {program} for {platform}")]
    Unnamed {
        url: String,
        program: &'static str,
        platform: String,
    },
    #[error("{url} has sha256 {got}, not the signed release's {named}")]
    Another {
        url: String,
        got: String,
        named: String,
    },
    #[error(transparent)]
    Home(#[from] Error),
}

/// What a folder holds once a release was offered to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placed {
    /// This release, put there now.
    Now,
    /// This release, there before.
    Before,
    /// A release as new as this one or newer, left as it is.
    Newer,
}

/// The release a channel names now.
pub struct Release<'a> {
    channel: &'a Channel,
    file: Vec<u8>,
    names: Named,
}

#[derive(Deserialize)]
struct Named {
    commit: Option<String>,
    #[serde(default)]
    time: u64,
    #[serde(default)]
    binaries: BTreeMap<String, Program>,
    #[serde(default)]
    halo: BTreeMap<String, Program>,
    #[serde(default)]
    found: BTreeMap<String, Program>,
    /// The other commands of the release, by the name each goes by in a folder.
    #[serde(default)]
    commands: BTreeMap<String, BTreeMap<String, Program>>,
}

#[derive(Deserialize)]
struct Program {
    url: String,
    sha256: String,
}

impl Channel {
    pub fn new(at: &str, key: &str) -> Channel {
        Channel {
            at: at.trim_end_matches('/').to_owned(),
            key: key.to_owned(),
            way: Arc::new(Tcp::default()),
        }
    }

    pub fn by(self, way: Arc<dyn Way>) -> Channel {
        Channel { way, ..self }
    }

    pub fn of_this_build() -> Channel {
        Channel::new(&published(), release_key())
    }

    pub fn at(&self) -> &str {
        &self.at
    }

    pub fn url(&self) -> String {
        format!("{}/{FILE}", self.at)
    }

    pub(crate) async fn answer(&self, url: &str) -> reqwest::Result<reqwest::Response> {
        let http = reqwest::Client::builder().build()?;
        let asked = http.get(url).build()?;
        self.way.ask(&http, asked).await
    }

    pub async fn signed(&self) -> Result<Signed, Refused> {
        let url = self.url();
        let read = archive::downloaded(self, &url, |_, _| {}).await;
        let file = read.map_err(|said| Refused::Unreached {
            url: url.clone(),
            said,
        })?;
        match signed::opened(&file, &self.key) {
            Ok(manifest) => Ok(Signed { file, manifest }),
            Err(said) => Err(Refused::Unsigned { url, said }),
        }
    }

    pub async fn newest(&self) -> Result<Release<'_>, Refused> {
        let Signed { file, manifest } = self.signed().await?;
        let names = serde_json::from_str(&manifest).map_err(|error| Refused::Unsigned {
            url: self.url(),
            said: error.to_string(),
        })?;
        Ok(Release {
            channel: self,
            file,
            names,
        })
    }

    /// What the signed file in `folder` names; none where it holds none this channel signed.
    fn kept_in(&self, folder: &Path) -> Result<Option<Named>, Error> {
        let kept = read(&folder.join(FILE))?;
        let manifest = kept.and_then(|file| signed::opened(&file, &self.key).ok());
        Ok(manifest.and_then(|manifest| serde_json::from_str(&manifest).ok()))
    }
}

impl Release<'_> {
    pub fn commit(&self) -> Option<&str> {
        self.names.commit.as_deref()
    }

    /// What tells it from every other release, and an earlier one from a later: the time of its commit, in seconds.
    pub fn number(&self) -> u64 {
        self.names.time
    }

    /// This release's `halo` for this platform, by its sha256.
    pub fn halo(&self) -> Result<BlobId, Refused> {
        let halo = self.halo_named()?;
        let sum = hex::decode(&halo.sha256).ok();
        let sum = sum.and_then(|sum| <[u8; 32]>::try_from(sum).ok());
        sum.map(BlobId::Sha256).ok_or_else(|| Refused::Unsigned {
            url: self.channel.url(),
            said: format!("{} is no sha256", halo.sha256),
        })
    }

    pub async fn halo_fetched(&self) -> Result<Vec<u8>, Refused> {
        self.halo_named()?.fetched(self.channel, |_, _| {}).await
    }

    fn halo_named(&self) -> Result<&Program, Refused> {
        self.program(&self.names.halo, HALO, &adopted::platform())
    }

    /// Puts this release's `ducktape` in `folder`, unless the one there is it or came of a release as new. It makes
    /// `folder` where that is missing, and never what `folder` stands in.
    pub async fn place(
        &self,
        folder: &Path,
        told: impl FnMut(u64, Option<u64>),
    ) -> Result<Placed, Refused> {
        self.placed(folder, |folder| std::fs::create_dir(folder), told)
            .await
    }

    /// Puts it as [`Release::place`] does in a folder that may be missing with all it stands in, which is made only once
    /// the program is there to put in it.
    pub async fn place_anew(
        &self,
        folder: &Path,
        told: impl FnMut(u64, Option<u64>),
    ) -> Result<Placed, Refused> {
        self.placed(folder, |folder| std::fs::create_dir_all(folder), told)
            .await
    }

    async fn placed(
        &self,
        folder: &Path,
        make: fn(&Path) -> std::io::Result<()>,
        told: impl FnMut(u64, Option<u64>),
    ) -> Result<Placed, Refused> {
        let platform = adopted::platform();
        let ducktape = self.program(&self.names.binaries, DUCKTAPE, &platform)?;
        let path = folder.join(DUCKTAPE);
        let held = sum_of(path.clone()).await?;
        let is_this_one = held.as_deref() == Some(ducktape.sha256.as_str());
        if is_this_one {
            self.signs_for(folder)?;
            return Ok(Placed::Before);
        }
        let kept = self.channel.kept_in(folder)?;
        let came_as_new = kept.is_some_and(|kept| {
            let came_of_it = kept.binaries.get(&platform).map(|kept| &kept.sha256);
            came_of_it.is_some() && came_of_it == held.as_ref() && kept.time >= self.names.time
        });
        if came_as_new {
            return Ok(Placed::Newer);
        }
        let program = ducktape.fetched(self.channel, told).await?;
        there(folder, make)?;
        put(path, program).await?;
        self.signs_for(folder)?;
        Ok(Placed::Now)
    }

    /// Puts what a person or an agent types in `folder`: `ducktape` as [`Release::place`] does, the founding command of
    /// the same release, the other commands it names for this platform, and the names git runs ducktape by.
    pub async fn commands(
        &self,
        folder: &Path,
        mut told: impl FnMut(u64, Option<u64>),
    ) -> Result<Placed, Refused> {
        let placed = self.place_anew(folder, &mut told).await?;
        if placed != Placed::Newer {
            let platform = adopted::platform();
            let found = self.program(&self.names.found, FOUND, &platform)?;
            let from = self.channel;
            found.put_at(from, folder.join(FOUND), &mut told).await?;
            for (name, built) in &self.names.commands {
                if let Some(command) = built.get(&platform) {
                    command.put_at(from, folder.join(name), &mut told).await?;
                }
            }
        }
        for name in GIT_NAMES {
            named_too(&folder.join(name))?;
        }
        Ok(placed)
    }

    fn program<'a>(
        &self,
        of: &'a BTreeMap<String, Program>,
        program: &'static str,
        platform: &str,
    ) -> Result<&'a Program, Refused> {
        of.get(platform).ok_or_else(|| Refused::Unnamed {
            url: self.channel.url(),
            program,
            platform: platform.to_owned(),
        })
    }

    fn signs_for(&self, folder: &Path) -> Result<(), Error> {
        let path = folder.join(FILE);
        let is_kept = read(&path)?.is_some_and(|kept| kept == self.file);
        match is_kept {
            true => Ok(()),
            false => whole::replace(&path, &self.file),
        }
    }
}

impl Program {
    /// Puts it at `path`, unless what is there is it.
    async fn put_at(
        &self,
        from: &Channel,
        path: PathBuf,
        told: impl FnMut(u64, Option<u64>),
    ) -> Result<(), Refused> {
        let held = sum_of(path.clone()).await?;
        let is_this_one = held.as_deref() == Some(self.sha256.as_str());
        match is_this_one {
            true => Ok(()),
            false => Ok(put(path, self.fetched(from, told).await?).await?),
        }
    }

    async fn fetched(
        &self,
        from: &Channel,
        told: impl FnMut(u64, Option<u64>),
    ) -> Result<Vec<u8>, Refused> {
        let url = &self.url;
        let program = archive::downloaded(from, url, told).await;
        let program = program.map_err(|said| Refused::Unreached {
            url: url.clone(),
            said,
        })?;
        let (program, got) = blocking(move || {
            let got = hex::encode(Sha256::digest(&program));
            Ok((program, got))
        })
        .await?;
        match got == self.sha256 {
            true => Ok(program),
            false => Err(Refused::Another {
                url: url.clone(),
                got,
                named: self.sha256.clone(),
            }),
        }
    }
}

async fn put(path: PathBuf, program: Vec<u8>) -> Result<(), Error> {
    blocking(move || whole::replace_program(&path, &program)).await
}

/// Runs `work`, which a program's size makes long, off the threads that serve.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    let worked = disk::cpus::spawn_computing(work).await;
    worked.map_err(|error| Error::Setup(error.to_string()))?
}

async fn sum_of(path: PathBuf) -> Result<Option<String>, Error> {
    blocking(move || {
        let mut file = match std::fs::File::open(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            opened => opened.on(path.display())?,
        };
        let (mut sum, mut bytes) = (Sha256::new(), vec![0; READ_AT_ONCE]);
        loop {
            match file.read(&mut bytes).on(path.display())? {
                0 => return Ok(Some(hex::encode(sum.finalize()))),
                read => sum.update(&bytes[..read]),
            }
        }
    })
    .await
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    match std::fs::read(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        read => read.map(Some).on(path.display()),
    }
}

fn there(folder: &Path, make: fn(&Path) -> std::io::Result<()>) -> Result<(), Error> {
    match make(folder) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        made => made.on(folder.display()),
    }
}

fn named_too(link: &Path) -> Result<(), Error> {
    let is_linked = std::fs::read_link(link).is_ok_and(|to| to == Path::new(DUCKTAPE));
    if is_linked {
        return Ok(());
    }
    match std::fs::remove_file(link) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(Error::io(link.display(), error));
        }
        _ => {}
    }
    std::os::unix::fs::symlink(DUCKTAPE, link).on(link.display())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Mutex;

    use axum::Router;
    use axum::extract::{Path as Asked, State};
    use axum::http::StatusCode;
    use axum::routing::get;
    use ed25519_dalek::{Signer as _, SigningKey};

    use super::*;

    type Files = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

    struct Published {
        channel: Channel,
        files: Files,
    }

    async fn served(
        State(files): State<Files>,
        Asked(file): Asked<String>,
    ) -> Result<Vec<u8>, StatusCode> {
        let files = files.lock().unwrap();
        files.get(&file).cloned().ok_or(StatusCode::NOT_FOUND)
    }

    fn publisher() -> Published {
        let files = Files::default();
        let routes = Router::new().route("/{file}", get(served));
        let routes = routes.with_state(files.clone());
        let release_key = hex::encode(key(7).verifying_key().as_bytes());
        let channel = Channel::new("http://publisher/", &release_key);
        let channel = channel.by(node_client::sim::way(routes));
        Published { channel, files }
    }

    const LETTERS: &str = "ducktape-letters";

    fn key(byte: u8) -> SigningKey {
        SigningKey::from_bytes(&[byte; 32])
    }

    impl Published {
        fn put(&self, name: &str, bytes: &[u8]) {
            let mut files = self.files.lock().unwrap();
            files.insert(name.to_owned(), bytes.to_vec());
        }

        fn release(&self, by: &SigningKey, time: u64, ducktape: &[u8]) {
            let found = [ducktape, b" founds"].concat();
            let letters = [ducktape, b" writes"].concat();
            self.put(DUCKTAPE, ducktape);
            self.put(FOUND, &found);
            self.put(LETTERS, &letters);
            let named = |name: &str, bytes: &[u8]| {
                let url = format!("{}/{name}", self.channel.at());
                let sha256 = hex::encode(Sha256::digest(bytes));
                serde_json::json!({ (adopted::platform()): { "url": url, "sha256": sha256 } })
            };
            let manifest = serde_json::json!({
                "commit": format!("c{time}"),
                "time": time,
                "binaries": named(DUCKTAPE, ducktape),
                "found": named(FOUND, &found),
                "commands": {
                    LETTERS: named(LETTERS, &letters),
                    "ducktape-elsewhere": { "another-platform": { "url": "", "sha256": "" } },
                },
            });
            let manifest = manifest.to_string();
            let signature = by.sign(&[signed::RELEASE_NS, manifest.as_bytes()].concat());
            let signature = hex::encode(signature.to_bytes());
            let file = serde_json::json!({ "manifest": manifest, "signature": signature });
            self.put(FILE, file.to_string().as_bytes());
        }

        async fn placed(&self, folder: &Path) -> Result<Placed, Refused> {
            self.channel.newest().await?.place(folder, |_, _| {}).await
        }
    }

    fn ducktape_in(folder: &Path) -> String {
        std::fs::read_to_string(folder.join(DUCKTAPE)).unwrap()
    }

    #[tokio::test]
    async fn a_ducktape_is_exchanged_for_a_later_release_and_never_for_an_earlier_one() {
        let publisher = publisher();
        let workspace = tempfile::tempdir().unwrap();
        let folder = workspace.path().join("bin");
        publisher.release(&key(7), 20, b"first");
        assert_eq!(publisher.placed(&folder).await.unwrap(), Placed::Now);
        let mode = std::fs::metadata(folder.join(DUCKTAPE))
            .unwrap()
            .permissions();
        assert_eq!(mode.mode() & 0o100, 0o100, "it runs");
        assert_eq!(publisher.placed(&folder).await.unwrap(), Placed::Before);
        publisher.release(&key(7), 19, b"earlier");
        assert_eq!(publisher.placed(&folder).await.unwrap(), Placed::Newer);
        assert_eq!(ducktape_in(&folder), "first");
        publisher.release(&key(7), 21, b"later");
        assert_eq!(publisher.placed(&folder).await.unwrap(), Placed::Now);
        assert_eq!(ducktape_in(&folder), "later");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn a_ducktape_no_release_there_accounts_for_is_exchanged() {
        let publisher = publisher();
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let by_hand = || std::fs::write(folder.join(DUCKTAPE), "by hand").unwrap();
        publisher.release(&key(7), 20, b"first");
        by_hand();
        assert_eq!(publisher.placed(folder).await.unwrap(), Placed::Now);
        by_hand();
        publisher.release(&key(7), 19, b"earlier");
        assert_eq!(publisher.placed(folder).await.unwrap(), Placed::Now);
        assert_eq!(ducktape_in(folder), "earlier");
    }

    #[tokio::test]
    async fn a_release_another_signed_or_a_file_it_does_not_name_changes_nothing() {
        let publisher = publisher();
        let workspace = tempfile::tempdir().unwrap();
        let folder = workspace.path().join("bin");
        publisher.release(&key(7), 20, b"first");
        publisher.placed(&folder).await.unwrap();
        publisher.release(&key(8), 21, b"a stranger's");
        let refused = publisher.placed(&folder).await.unwrap_err();
        assert!(matches!(refused, Refused::Unsigned { .. }), "{refused}");
        publisher.release(&key(7), 22, b"later");
        publisher.put(DUCKTAPE, b"cut short");
        let refused = publisher.placed(&folder).await.unwrap_err();
        assert!(matches!(refused, Refused::Another { .. }), "{refused}");
        publisher.files.lock().unwrap().clear();
        let refused = publisher.placed(&folder).await.unwrap_err();
        assert!(matches!(refused, Refused::Unreached { .. }), "{refused}");
        assert_eq!(ducktape_in(&folder), "first");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn a_workspace_that_was_removed_is_not_made_again() {
        let publisher = publisher();
        publisher.release(&key(7), 20, b"first");
        let home = tempfile::tempdir().unwrap();
        let workspace = home.path().join("removed");
        assert!(publisher.placed(&workspace.join("bin")).await.is_err());
        assert!(!workspace.exists());
    }

    #[tokio::test]
    async fn a_new_workspace_is_made_only_with_a_ducktape_to_put_in_it() {
        let publisher = publisher();
        let home = tempfile::tempdir().unwrap();
        let workspace = home.path().join("nodes").join("new");
        let anew = || async {
            let release = publisher.channel.newest().await.unwrap();
            release.place_anew(&workspace.join("bin"), |_, _| {}).await
        };
        publisher.release(&key(7), 20, b"first");
        publisher.put(DUCKTAPE, b"cut short");
        assert!(anew().await.is_err());
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
        publisher.put(DUCKTAPE, b"first");
        assert_eq!(anew().await.unwrap(), Placed::Now);
        assert_eq!(ducktape_in(&workspace.join("bin")), "first");
    }

    #[tokio::test]
    async fn the_commands_of_one_release_stand_together_with_the_names_git_runs_it_by() {
        let publisher = publisher();
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let get = || async {
            let release = publisher.channel.newest().await.unwrap();
            release.commands(folder, |_, _| {}).await.unwrap()
        };
        let found = || std::fs::read_to_string(folder.join(FOUND)).unwrap();
        let letters = || std::fs::read_to_string(folder.join(LETTERS)).unwrap();
        publisher.release(&key(7), 20, b"first");
        std::fs::write(folder.join(DUCKTAPE), "first").unwrap();
        std::fs::write(folder.join("git-duck"), "another's").unwrap();
        assert_eq!(get().await, Placed::Before, "curl put it there");
        assert_eq!(found(), "first founds");
        assert_eq!(letters(), "first writes");
        assert!(!folder.join("ducktape-elsewhere").exists());
        for name in GIT_NAMES {
            assert_eq!(std::fs::read_to_string(folder.join(name)).unwrap(), "first");
        }
        publisher.release(&key(7), 21, b"later");
        assert_eq!(get().await, Placed::Now);
        assert_eq!(found(), "later founds");
        assert_eq!(letters(), "later writes");
        publisher.release(&key(7), 20, b"first");
        assert_eq!(get().await, Placed::Newer);
        assert_eq!(found(), "later founds");
        assert_eq!(letters(), "later writes");
    }
}
