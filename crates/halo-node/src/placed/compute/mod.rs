//! A placed program's confined runs (`process` Confined): each in its own work tree under its
//! placement's folder, on Linux wrapped in bubblewrap with Landlock and seccomp inside, on macOS
//! under Seatbelt, as the halo's user or, where it serves others' work, a user of its own.
pub(crate) mod backend;
pub(crate) mod cache;
pub(crate) mod cgroup;
pub(crate) mod decide;
pub(crate) mod group;
pub(crate) mod keep;
pub(crate) mod log;
pub(crate) mod out;
pub(crate) mod ready;
pub(crate) mod run;
#[cfg(target_os = "macos")]
pub(crate) mod run_as;
pub(crate) mod wrap;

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

#[cfg(target_os = "macos")]
pub fn helped() -> Option<std::process::ExitCode> {
    run_as::helped()
}

pub(crate) struct Machine {
    pub(crate) read: Vec<std::path::PathBuf>,
    pub(crate) connect: Option<Vec<u16>>,
    pub(crate) toolchains: std::collections::BTreeMap<String, std::path::PathBuf>,
    pub(crate) helper: std::path::PathBuf,
    pub(crate) mirrors: std::path::PathBuf,
    pub(crate) xcode: Option<ready::Xcode>,
    pub(crate) runs_as: group::RunsAs,
}

pub(crate) fn blob_text(id: &abi::BlobId) -> String {
    let kind = match id.kind() {
        abi::HashKind::Sha256 => "sha256",
        abi::HashKind::Sha1 => "sha1",
    };
    format!("{kind}:{}", hex::encode(id.digest()))
}

pub(crate) fn blob_id(text: &str) -> Result<abi::BlobId, String> {
    let (kind, digest) = text
        .split_once(':')
        .ok_or("a blob id is sha256:<hex> or sha1:<hex>")?;
    let digest = hex::decode(digest).sentence()?;
    match kind {
        "sha256" => Ok(abi::BlobId::Sha256(
            digest
                .try_into()
                .map_err(|_| "a sha256 digest is 32 bytes")?,
        )),
        "sha1" => Ok(abi::BlobId::Sha1(
            digest.try_into().map_err(|_| "a sha1 digest is 20 bytes")?,
        )),
        other => Err(format!("unknown hash kind {other}")),
    }
}

pub(crate) struct Talk {
    pub(crate) client: node_client::Client,
    pub(crate) reachable_base: String,
    pub(crate) key: commonware_cryptography::ed25519::PrivateKey,
    pub(crate) placing: Option<super::retain::Reading>,
    pub(crate) heads: tokio::sync::watch::Receiver<Option<node_client::wire::Head>>,
}

pub(crate) trait Sentence<T> {
    fn sentence(self) -> Result<T, String>;
}

impl<T, E: std::fmt::Display> Sentence<T> for Result<T, E> {
    fn sentence(self) -> Result<T, String> {
        self.map_err(|error| error.to_string())
    }
}
