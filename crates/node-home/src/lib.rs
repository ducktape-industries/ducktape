//! A node's home folder without the node: its keys, settings, logs and web app, and what a computer does for a node that
//! is down, which no frame reaches: the release it is given, its start, its keeper, its stop and its removal.
//! noded and halo-node open a home through it.

pub mod adopted;
pub mod archive;
mod built;
pub mod codings;
mod config;
pub mod cpus;
pub mod download;
mod firewall;
mod hold;
mod inherited;
mod kept;
pub mod lifetime;
mod logout;
mod logs;
pub mod mac_app;
pub mod names;
pub mod nodes;
mod open_files;
pub mod out;
pub mod program_logs;
pub mod release;
pub mod removal;
pub mod service;
mod signal;
mod sockets;
mod web;
mod whole;
mod workspace;

use abi::Refusal;

pub use built::{build_commit, build_time, build_version};
pub use config::{
    ArtifactSettings, ConsensusSettings, DEFAULT_HTTP, DEFAULT_LOG, KeepBlocks, LightSettings,
    LoadSettings, Settings, coordinators, permits,
};
pub use cpus::CpuList;
pub use firewall::firewall_asks_about;
pub use hold::{End, Hold, Holder, Keeping, NodeEnded, Phase, Record, Turn};
pub use kept::kept_here;
pub use logout::stops_at_logout;
pub use logs::{Logs, RING};
pub use names::RUNTIME;
pub use open_files::raise_open_file_limit;
pub use signal::{signalled, stop_asked, was_asked};
pub use sockets::{Place, settle_sockets};
pub use web::{Pairing, Placement, Web};
pub use workspace::{Descriptor, HaloNode, HaloOwner, Invited, Workspace, coordinators_in, invite};

pub fn computer_name() -> String {
    let named = rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned();
    match named.split_once('.') {
        Some((name, _)) if !name.is_empty() => name.to_owned(),
        _ => named,
    }
}

const PREFLIGHT_KEPT: std::time::Duration = std::time::Duration::from_secs(2 * 60 * 60);

pub fn cors() -> tower_http::cors::CorsLayer {
    use tower_http::cors::{Any, CorsLayer};
    CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any)
        .allow_private_network(true)
        .max_age(PREFLIGHT_KEPT)
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{on}: {error}")]
    Io { on: String, error: std::io::Error },
    #[error("{} is refused: {reason}", .path.display())]
    Settings {
        path: std::path::PathBuf,
        reason: String,
    },
    #[error("{count} is past the {most} a tokio semaphore holds")]
    PastPermits {
        count: std::num::NonZeroUsize,
        most: usize,
    },
    #[error("not hex: {0}")]
    Hex(#[from] hex::FromHexError),
    #[error("{0}")]
    Address(String),
    #[error("the workspace is corrupt: {0}")]
    Corrupt(String),
    #[error("{0}")]
    NetworkName(String),
    #[error("refused: {}: {}", .0.reason, .0.sentence)]
    Refused(Refusal),
    #[error(
        "{} holds no key: a node signs with a key its deployment names with --node-keys or one \
         minted in its own workspace, and a copy of another node's home holds none; open a copy \
         as `ducktape fork new`",
        .0.display()
    )]
    NoKey(std::path::PathBuf),
    #[error("{} already holds a key; `ducktape identity` prints it", .0.display())]
    KeyExists(std::path::PathBuf),
    #[error(
        "a fork signs only with a key minted in its own workspace, never with one --node-keys \
         names at {}",
        .0.display()
    )]
    ForeignForkKeys(std::path::PathBuf),
    #[error("{0}")]
    Setup(String),
    #[error("another process holds {}", .0.display())]
    Held(std::path::PathBuf),
    #[error("the artifact pairing is refused: {0}")]
    Artifact(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn io(on: impl std::fmt::Display, error: std::io::Error) -> Error {
        Error::Io {
            on: on.to_string(),
            error,
        }
    }
}

pub trait On<T> {
    fn on(self, on: impl std::fmt::Display) -> Result<T>;
}

impl<T> On<T> for std::io::Result<T> {
    fn on(self, on: impl std::fmt::Display) -> Result<T> {
        self.map_err(|error| Error::io(on, error))
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use axum::response::Response;
    use axum::routing::get;
    use tower::ServiceExt as _;

    async fn answered(request: Request<Body>) -> Response {
        let app = Router::new()
            .route("/ok", get(|| async { "ok" }))
            .route("/refused", get(|| async { (StatusCode::FORBIDDEN, "no") }))
            .layer(super::cors());
        app.oneshot(request).await.unwrap()
    }

    fn said<'a>(answer: &'a Response, name: &str) -> Option<&'a [u8]> {
        answer.headers().get(name).map(|value| value.as_bytes())
    }

    #[tokio::test]
    async fn a_node_answers_a_browser_of_any_origin_on_every_answer() {
        for path in ["/ok", "/refused", "/unrouted"] {
            let asked = Request::get(path)
                .header(header::ORIGIN, "https://any.example")
                .body(Body::empty())
                .unwrap();
            let answer = answered(asked).await;
            let allowed = said(&answer, header::ACCESS_CONTROL_ALLOW_ORIGIN.as_str());
            assert_eq!(allowed, Some(&b"*"[..]), "{path}");
        }
    }

    #[tokio::test]
    async fn a_public_pages_preflight_to_a_private_node_is_allowed() {
        let preflight = Request::builder()
            .method("OPTIONS")
            .uri("/ok")
            .header(header::ORIGIN, "https://any.example")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header("access-control-request-private-network", "true")
            .body(Body::empty())
            .unwrap();
        let answer = answered(preflight).await;
        let private = said(&answer, "access-control-allow-private-network");
        assert_eq!(private, Some(&b"true"[..]));
    }
}
