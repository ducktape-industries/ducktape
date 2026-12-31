//! A placed program's confined runs (`process` Steps): each in its own work tree under its
//! placement's folder, on Linux wrapped in bubblewrap with Landlock and seccomp inside, on macOS
//! under Seatbelt. All run as the user running the halo.
mod ask;
pub(crate) mod backend;
pub(crate) mod cache;
pub(crate) mod cgroup;
pub(crate) mod decide;
mod end;
pub(crate) mod group;
pub(crate) mod handed;
pub(crate) mod keep;
pub(crate) mod log;
pub(crate) mod out;
pub(crate) mod ready;
pub(crate) mod run;
pub(crate) mod seats;
pub(crate) mod used;
pub(crate) mod wrap;

use crate::attached::way::Network;

pub(crate) const TARGET: &str = "halo::compute";

/// The system a halo confines its runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum System {
    /// Linux: bubblewrap, Landlock and seccomp.
    Linux,
    /// macOS: Seatbelt.
    Mac,
    /// Anywhere else: no run is confined.
    Other,
}

impl System {
    pub(crate) const THIS: System = match (cfg!(target_os = "linux"), cfg!(target_os = "macos")) {
        (true, _) => System::Linux,
        (false, true) => System::Mac,
        (false, false) => System::Other,
    };
}

pub(crate) struct Machine {
    pub(crate) read: Vec<std::path::PathBuf>,
    pub(crate) opened: Vec<std::path::PathBuf>,
    pub(crate) connect: Option<Vec<u16>>,
    pub(crate) toolchains: std::collections::BTreeMap<String, std::path::PathBuf>,
    pub(crate) xcode: Option<ready::Xcode>,
}

pub(crate) fn blob_text(id: &abi::BlobId) -> String {
    let kind = match id.kind() {
        abi::HashKind::Sha256 => "sha256",
        abi::HashKind::Sha1 => "sha1",
    };
    format!("{kind}:{}", hex::encode(id.digest()))
}

pub(crate) struct Talk {
    pub(crate) client: node_client::Client,
    pub(crate) own_api: crate::attached::OwnApi,
    pub(crate) blobs: super::blobs::Blobs,
    pub(crate) key: commonware_cryptography::ed25519::PrivateKey,
    pub(crate) placing: Option<super::retain::Reading>,
    pub(crate) heads: tokio::sync::watch::Receiver<Option<node_client::wire::Head>>,
}

impl Talk {
    /// Asks the node, and again at its next head for as long as it is away.
    pub(crate) async fn asked<T, F>(
        &self,
        asking: &str,
        ask: impl Fn() -> F,
    ) -> node_client::Result<T>
    where
        F: Future<Output = node_client::Result<T>>,
    {
        let mut heads = self.heads.clone();
        super::state::asked(ask, &mut heads, asking).await
    }

    pub(crate) async fn network(&self) -> node_client::Result<Network> {
        let ask = || Network::asked(&self.client, &self.key);
        self.asked("network", ask).await
    }
}

pub(crate) trait Sentence<T> {
    fn sentence(self) -> Result<T, String>;
}

impl<T, E: std::fmt::Display> Sentence<T> for Result<T, E> {
    fn sentence(self) -> Result<T, String> {
        self.map_err(|error| error.to_string())
    }
}
