//! The web app a node serves under `/app`, placed beside the node's start from a folder or the archive its build
//! names, and the artifact loader the node's settings pair with its pages, answered on the artifact origin's host
//! under the policy the web app packs beside it: what an artifact may load is the app's to say.
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use node_client::wire::{Artifact, route};
use tokio::sync::watch;
use tower::ServiceExt as _;
use tower_http::services::{ServeDir, ServeFile};

use crate::config::ArtifactSettings;
use crate::{Error, Result, Settings, Workspace, archive};

const OLDER_FOLDER: &str = "web";
const OLDER_PART: &str = "web.part";
const FOLDER_PREFIX: &str = "web-";
const PAGE: &str = "index.html";
const WORKER: &str = "sw.js";
const APP: &str = "/app";
const LOADER: &str = "artifact";
const POLICY: &str = "policy";
const NOTHING_LOADS: HeaderValue = HeaderValue::from_static("default-src 'none'");

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Folder(PathBuf),
    Archive { url: String, sha256: [u8; 32] },
}

/// Where the node's web app stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placement {
    /// The build names no archive and the node was started with no folder.
    Unnamed,
    /// The archive at this URL is being fetched and checked.
    Placing { url: String },
    /// The folder the page is served from.
    Placed(PathBuf),
    /// The archive at this URL was not placed, for this reason.
    Failed { url: String, reason: String },
}

/// An artifact origin and the page origins its loader takes messages from, with the host its requests name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pairing {
    artifact: Artifact,
    host: String,
}

impl Pairing {
    pub fn settled(workspace: &Workspace, flags: &Settings) -> Result<Option<Pairing>> {
        let file = workspace.settings()?;
        Pairing::of(&flags.artifact.clone().over(file.artifact))
    }

    pub fn of(settings: &ArtifactSettings) -> Result<Option<Pairing>> {
        let Some(named) = &settings.origin else {
            return match settings.pages.is_empty() {
                true => Ok(None),
                false => Err(Error::Artifact(
                    "artifact pages are named, but no artifact origin whose loader takes them"
                        .into(),
                )),
            };
        };
        let (origin, host) = origin_of(named)?;
        let pages = settings
            .pages
            .iter()
            .map(|page| origin_of(page).map(|(origin, _)| origin))
            .collect::<Result<Vec<_>>>()?;
        if pages.is_empty() {
            return Err(Error::Artifact(format!(
                "the artifact origin {origin} pairs with no page: name each with --artifact-page"
            )));
        }
        let loader_is_a_page = pages.contains(&origin);
        if loader_is_a_page {
            return Err(Error::Artifact(format!(
                "the artifact origin {origin} is also a page origin, so every artifact would share the page's \
                 storage and keys"
            )));
        }
        Ok(Some(Pairing {
            artifact: Artifact { origin, pages },
            host,
        }))
    }

    pub fn artifact(&self) -> &Artifact {
        &self.artifact
    }
}

fn origin_of(named: &str) -> Result<(String, String)> {
    let refused = |why: &str| Error::Artifact(format!("{named} is not an origin: {why}"));
    let url = url::Url::parse(named).map_err(|error| refused(&error.to_string()))?;
    let web = matches!(url.scheme(), "http" | "https");
    let bare = url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    let Some(host) = url.host_str() else {
        return Err(refused("it names no host"));
    };
    match (web, bare) {
        (true, true) => {}
        (false, _) => return Err(refused("its scheme is neither http nor https")),
        (true, false) => return Err(refused("it holds more than a scheme, a host and a port")),
    }
    let host = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    Ok((
        url.origin().ascii_serialization(),
        host.to_ascii_lowercase(),
    ))
}

/// The node's web app and artifact loader: the placement its page answers from and the pairing its loader answers with.
#[derive(Clone)]
pub struct Web {
    placement: Arc<watch::Sender<Placement>>,
    pairing: Option<Arc<Pairing>>,
}

impl Web {
    pub fn unnamed() -> Web {
        Web::of(Placement::Unnamed, None)
    }

    fn of(placement: Placement, pairing: Option<Pairing>) -> Web {
        Web {
            placement: Arc::new(watch::Sender::new(placement)),
            pairing: pairing.map(Arc::new),
        }
    }

    pub fn start(workspace: &Workspace, page: Option<&Page>, pairing: Option<Pairing>) -> Web {
        let dir = workspace.dir();
        let (url, sha256) = match page {
            None => return Web::of(Placement::Unnamed, pairing),
            Some(Page::Folder(folder)) => {
                left_behind(dir, None);
                return Web::of(Placement::Placed(folder.clone()), pairing);
            }
            Some(Page::Archive { url, sha256 }) => (url.clone(), *sha256),
        };
        let name = folder_of(&sha256);
        let sum = hex::encode(sha256);
        let held = archive::unpacked(dir, &name).is_some_and(|kept| kept == sum);
        if held {
            left_behind(dir, Some(&name));
            return Web::of(Placement::Placed(dir.join(name)), pairing);
        }
        let web = Web::of(Placement::Placing { url: url.clone() }, pairing);
        tokio::spawn(placed(
            web.placement.clone(),
            dir.to_path_buf(),
            url,
            sha256,
        ));
        web
    }

    pub fn placement(&self) -> Placement {
        self.placement.borrow().clone()
    }

    pub fn artifact(&self) -> Option<&Artifact> {
        self.pairing.as_deref().map(Pairing::artifact)
    }

    pub fn served(&self, routes: Router) -> Router {
        let page = get(answer_page).with_state(self.clone());
        let routes = routes
            .route("/", get(to_the_page))
            .route(APP, get(to_the_page))
            .route("/app/", page.clone())
            .route("/app/{*path}", page)
            .route(
                route::ARTIFACT,
                get(answer_artifact).with_state(self.clone()),
            );
        let Some(pairing) = &self.pairing else {
            return routes;
        };
        by_host(pairing.host.clone(), self.loader(pairing.clone()), routes)
    }

    fn loader(&self, pairing: Arc<Pairing>) -> Router {
        Router::new()
            .route("/", get(answer_loader_page))
            .route("/index.html", get(answer_loader_page))
            .route("/sw.js", get(answer_loader_worker))
            .route("/pages", get(answer_pages).with_state(pairing))
            .fallback(unloaded)
            .layer(middleware::from_fn_with_state(self.clone(), under_policy))
    }
}

fn folder_of(sha256: &[u8; 32]) -> String {
    format!("{FOLDER_PREFIX}{}", hex::encode(sha256))
}

async fn placed(
    placement: Arc<watch::Sender<Placement>>,
    dir: PathBuf,
    url: String,
    sha256: [u8; 32],
) {
    let name = folder_of(&sha256);
    let settled = match fetched_and_unpacked(&dir, &name, &url, &sha256).await {
        Ok(folder) => {
            left_behind(&dir, Some(&name));
            tracing::info!(target: "ducktape::web", event = "web_placed", "the web app is placed");
            Placement::Placed(folder)
        }
        Err(error) => {
            tracing::warn!(target: "ducktape::web", event = "web_unplaced", %error, "the web app is not placed, so /app answers why");
            Placement::Failed {
                url,
                reason: error.to_string(),
            }
        }
    };
    placement.send_replace(settled);
}

async fn fetched_and_unpacked(
    dir: &Path,
    name: &str,
    url: &str,
    sha256: &[u8; 32],
) -> Result<PathBuf> {
    let bytes = archive::fetched("web app files", url, sha256, |_, _| {}).await?;
    let folder = dir.join(name);
    let part = dir.join(format!("{name}.part"));
    archive::unpacked_once(bytes, hex::encode(sha256), part, folder.clone()).await?;
    Ok(folder)
}

fn left_behind(dir: &Path, kept: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let older = is_web_folder(name) && Some(name) != kept;
        if older {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
}

fn is_web_folder(name: &str) -> bool {
    let named_by_its_sum = name
        .strip_prefix(FOLDER_PREFIX)
        .is_some_and(|sum| sum.len() == 64 && sum.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let older = name == OLDER_FOLDER || name == OLDER_PART;
    named_by_its_sum || older
}

type Said = (StatusCode, String);

fn placed_or_said(placement: Placement) -> std::result::Result<PathBuf, Said> {
    match placement {
        Placement::Placed(folder) => Ok(folder),
        Placement::Placing { url } => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!("this node is fetching its web app from {url}"),
        )),
        Placement::Failed { url, reason } => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "this node did not place its web app from {url}: {reason}. It fetches it again when it next starts."
            ),
        )),
        Placement::Unnamed => Err((
            StatusCode::NOT_FOUND,
            "this node serves no web app: its build names none and it was started with no --web folder".into(),
        )),
    }
}

async fn to_the_page(uri: Uri) -> Response {
    let to = match uri.query() {
        Some(query) => format!("{APP}/?{query}"),
        None => format!("{APP}/"),
    };
    uncached(Redirect::to(&to).into_response())
}

async fn answer_page(State(web): State<Web>, request: Request) -> Response {
    let folder = match placed_or_said(web.placement()) {
        Ok(folder) => folder,
        Err(said) => return uncached(said.into_response()),
    };
    let (mut parts, body) = request.into_parts();
    let path = beneath_app(parts.uri.path()).to_owned();
    let asks_for_the_loader = path == "/artifact" || path.starts_with("/artifact/");
    if asks_for_the_loader {
        let said = (
            StatusCode::NOT_FOUND,
            "the artifact loader is served only on its own origin",
        );
        return uncached(said.into_response());
    }
    parts.uri = match with_path(&parts.uri, &path) {
        Ok(uri) => uri,
        Err(said) => return uncached(said.into_response()),
    };
    let page = ServeFile::new(folder.join(PAGE))
        .precompressed_br()
        .precompressed_gzip();
    let files = ServeDir::new(&folder)
        .precompressed_br()
        .precompressed_gzip()
        .fallback(page);
    let answer = files.oneshot(Request::from_parts(parts, body)).await;
    uncached(answered(answer))
}

fn beneath_app(path: &str) -> &str {
    path.strip_prefix(APP).unwrap_or(path)
}

fn with_path(uri: &Uri, path: &str) -> std::result::Result<Uri, Said> {
    let path_and_query = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    Uri::try_from(path_and_query).map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))
}

fn answered<B>(answer: std::result::Result<axum::http::Response<B>, Infallible>) -> Response
where
    axum::http::Response<B>: IntoResponse,
{
    match answer {
        Ok(answer) => answer.into_response(),
        Err(never) => match never {},
    }
}

async fn answer_artifact(State(web): State<Web>) -> Vec<u8> {
    abi::encode(&web.artifact().cloned())
}

/// The placed web app's `artifact` folder, as the loader's answers read it.
#[derive(Clone)]
struct Loader(PathBuf);

/// Every answer of the artifact origin goes out under the policy packed beside the loader: an artifact shares that
/// origin, so it could script any answer that carried none. With no policy to send, nothing of the loader is served.
async fn under_policy(State(web): State<Web>, mut request: Request, next: Next) -> Response {
    let (answer, policy) = match loader_and_policy(&web).await {
        Ok((loader, policy)) => {
            request.extensions_mut().insert(loader);
            (next.run(request).await, policy)
        }
        Err(said) => (said.into_response(), NOTHING_LOADS),
    };
    let mut answer = uncached(answer);
    answer
        .headers_mut()
        .insert(header::CONTENT_SECURITY_POLICY, policy);
    answer
}

async fn loader_and_policy(web: &Web) -> std::result::Result<(Loader, HeaderValue), Said> {
    let folder = placed_or_said(web.placement())?.join(LOADER);
    let unsaid = |why: String| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("this node's web app does not say what an artifact may load: {why}"),
        )
    };
    let policy = tokio::fs::read(folder.join(POLICY))
        .await
        .map_err(|error| unsaid(error.to_string()))?;
    let policy =
        HeaderValue::from_bytes(policy.trim_ascii()).map_err(|error| unsaid(error.to_string()))?;
    match policy.is_empty() {
        true => Err(unsaid("its policy is empty".into())),
        false => Ok((Loader(folder), policy)),
    }
}

async fn answer_loader_page(Extension(loader): Extension<Loader>, request: Request) -> Response {
    loader_file(loader, PAGE, request).await
}

async fn answer_loader_worker(Extension(loader): Extension<Loader>, request: Request) -> Response {
    loader_file(loader, WORKER, request).await
}

async fn loader_file(Loader(folder): Loader, file: &str, request: Request) -> Response {
    let served = ServeFile::new(folder.join(file))
        .precompressed_br()
        .precompressed_gzip();
    answered(served.oneshot(request).await)
}

async fn answer_pages(State(pairing): State<Arc<Pairing>>) -> Response {
    Json(&pairing.artifact.pages).into_response()
}

async fn unloaded() -> Response {
    let said = (
        StatusCode::NOT_FOUND,
        "the artifact origin serves only its loader: /, /index.html, /sw.js and /pages",
    );
    said.into_response()
}

fn uncached(mut answer: Response) -> Response {
    answer
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    answer
}

fn by_host(host: String, loader: Router, page: Router) -> Router {
    let routed = tower::service_fn(move |request: Request| {
        let for_the_loader =
            asked_host(&request).is_some_and(|asked| asked.eq_ignore_ascii_case(&host));
        let to = match for_the_loader {
            true => loader.clone(),
            false => page.clone(),
        };
        to.oneshot(request)
    });
    Router::new().fallback_service(routed)
}

fn asked_host(request: &Request) -> Option<&str> {
    let authority = request
        .uri()
        .authority()
        .map(|authority| authority.as_str());
    let header = request
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok());
    authority.or(header)
}

#[cfg(test)]
mod tests;
