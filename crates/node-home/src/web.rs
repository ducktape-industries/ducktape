//! The web app a node serves under `/app`: its own folder, else the last archive placed whole beside the node's
//! start, and the artifact loader the node's settings pair with its pages, answered on the artifact origin's host
//! under the policy the web app packs beside it: what an artifact may load is the app's to say.
//! A network goes back to an older page as it went to a newer one, so a browser that kept a file of one page is told by
//! the file's entity tag, never by its date, whether the page served now has it so (`taken_from`).
use std::convert::Infallible;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::BlobId;
use async_compression::Level;
use async_compression::tokio::bufread::{BrotliDecoder, GzipEncoder};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use futures::TryStreamExt as _;
use node_client::wire::{Artifact, route};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, BufReader};
use tokio::sync::watch;
use tokio_util::io::{ReaderStream, StreamReader};
use tower::{Service, ServiceExt as _};
use tower_http::services::fs::ServeFileSystemResponseBody;
use tower_http::services::{ServeDir, ServeFile};

use crate::config::ArtifactSettings;
use crate::{Error, On as _, Result, Settings, Workspace, archive, codings};

const OLDER_FOLDER: &str = "web";
const OLDER_PART: &str = "web.part";
const FOLDER_PREFIX: &str = "web-";
const PART: &str = ".part";
const PAGE: &str = "index.html";
const BROTLI: &str = "br";
const GZIP: &str = "gzip";
const BROTLI_BUFFER: usize = 1 << 16;
const WORKER: &str = "sw.js";
const APP: &str = "/app";
const LOADER: &str = "artifact";
const POLICY: &str = "policy";
const NOTHING_LOADS: HeaderValue = HeaderValue::from_static("default-src 'none'");

/// Where the node's web app stands, with the words that say which page it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placement {
    /// The node has no page and none is named.
    Unnamed,
    /// The node has no page yet: this one is on its way.
    Placing { page: String },
    /// The folder this page is served from.
    Placed { folder: PathBuf, page: String },
    /// The node has no page: this one was not placed, for this reason.
    Failed { page: String, reason: String },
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

/// The node's web app and artifact loader: the placement its page answers from, the folder an archive is placed in
/// when the node has no page of its own, and the pairing its loader answers with.
#[derive(Clone)]
pub struct Web {
    placement: Arc<watch::Sender<Placement>>,
    pairing: Option<Arc<Pairing>>,
    placed_in: Option<Arc<Path>>,
}

impl Web {
    pub fn unnamed() -> Web {
        Web::of(Placement::Unnamed, None)
    }

    fn of(placement: Placement, pairing: Option<Pairing>) -> Web {
        Web {
            placement: Arc::new(watch::Sender::new(placement)),
            pairing: pairing.map(Arc::new),
            placed_in: None,
        }
    }

    pub fn start(workspace: &Workspace, own: Option<&Path>, pairing: Option<Pairing>) -> Web {
        let dir = workspace.dir();
        let web = Web::of(Placement::Unnamed, pairing);
        if let Some(folder) = own {
            left_behind(dir, None);
            let page = format!("the folder {} this node was given", folder.display());
            web.serves(folder.to_path_buf(), page);
            return web;
        }
        if let Some(folder) = last_placed(dir) {
            web.serves(folder, "the one this node served before".to_owned());
        }
        Web {
            placed_in: Some(dir.into()),
            ..web
        }
    }

    pub fn placement(&self) -> Placement {
        self.placement.borrow().clone()
    }

    pub fn placements(&self) -> watch::Receiver<Placement> {
        self.placement.subscribe()
    }

    /// The placement once no page is on its way: whoever opens the node as it first starts waits for its page.
    async fn settled(&self) -> Placement {
        let mut placements = self.placements();
        let on_its_way = |now: &Placement| matches!(now, Placement::Placing { .. });
        let settled = placements.wait_for(|now| !on_its_way(now)).await;
        settled.map_or_else(|_| self.placement(), |now| now.clone())
    }

    pub fn takes_archives(&self) -> bool {
        self.placed_in.is_some()
    }

    fn has_a_page(&self) -> bool {
        matches!(self.placement(), Placement::Placed { .. })
    }

    pub fn keeps(&self, archive: &BlobId, page: &str) -> bool {
        let Placement::Placed { folder, .. } = self.placement() else {
            return false;
        };
        let kept = folder.file_name() == Some(folder_of(archive).as_ref());
        if kept {
            self.serves(folder, page.to_owned());
        }
        kept
    }

    pub fn awaits(&self, page: &str) {
        self.without_a_page(Placement::Placing {
            page: page.to_owned(),
        });
    }

    pub fn lacks(&self, page: &str, why: &str) {
        let stays = self.has_a_page();
        tracing::warn!(target: "ducktape::web", event = "web_unplaced", page, error = why, stays, "this web app is not placed: the node goes on with the page it has, or /app answers why it has none");
        self.without_a_page(Placement::Failed {
            page: page.to_owned(),
            reason: why.to_owned(),
        });
    }

    /// Ends the wait for a page that is still on its way: nobody will place it any more, for this reason.
    pub fn gives_up(&self, why: &str) {
        if let Placement::Placing { page } = self.placement() {
            self.lacks(&page, why);
        }
    }

    pub async fn place(&self, archive: BlobId, bytes: Vec<u8>, page: &str) {
        let Some(dir) = self.placed_in.clone() else {
            return;
        };
        let into = dir.clone();
        let unpacking = tokio::task::spawn_blocking(move || placed(&into, &archive, &bytes));
        match unpacking.await {
            Ok(Ok(folder)) => self.serves(folder, page.to_owned()),
            Ok(Err(error)) => return self.lacks(page, &error.to_string()),
            Err(error) => return self.lacks(page, &error.to_string()),
        }
        let web = self.clone();
        let leaving = tokio::task::spawn_blocking(move || web.leaves_the_rest(&dir));
        leaving.await.ok();
    }

    fn leaves_the_rest(&self, dir: &Path) {
        let Placement::Placed { folder, .. } = self.placement() else {
            return;
        };
        left_behind(dir, folder.file_name().and_then(|name| name.to_str()));
    }

    fn serves(&self, folder: PathBuf, page: String) {
        tracing::info!(target: "ducktape::web", event = "web_placed", page, folder = %folder.display(), "the node serves this web app");
        self.placement
            .send_replace(Placement::Placed { folder, page });
    }

    fn without_a_page(&self, placement: Placement) {
        self.placement.send_if_modified(|now| {
            let has_a_page = matches!(now, Placement::Placed { .. });
            if !has_a_page {
                *now = placement;
            }
            !has_a_page
        });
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
        let artifact_host = ArtifactHost {
            host: pairing.host.as_str().into(),
            loader: self.loader(pairing.clone()),
        };
        routes.layer(middleware::from_fn_with_state(artifact_host, by_host))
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

fn folder_of(archive: &BlobId) -> String {
    folder_named(&hex::encode(archive.digest()))
}

/// The folder an archive of this sha256 is unpacked in, as the archive ships it. An earlier core made
/// a plain and a gzip copy of each file and serves nothing else, in the folder `made_by_an_earlier_core`
/// names: each core takes the other's for no page of its own, and places one.
fn folder_named(sum: &str) -> String {
    let form = Sha256::digest(format!("as shipped {sum}"));
    format!("{FOLDER_PREFIX}{}", hex::encode(form))
}

fn made_by_an_earlier_core(sum: &str) -> String {
    format!("{FOLDER_PREFIX}{sum}")
}

fn last_placed(dir: &Path) -> Option<PathBuf> {
    let whole = std::fs::read_dir(dir).ok()?.flatten().filter(|entry| {
        let name = entry.file_name();
        name.to_str().is_some_and(|name| is_whole(dir, name))
    });
    let placed_at = |entry: &std::fs::DirEntry| entry.metadata()?.modified();
    whole
        .max_by_key(|entry| placed_at(entry).ok())
        .map(|entry| entry.path())
}

fn is_whole(dir: &Path, name: &str) -> bool {
    archive::unpacked(dir, name).is_some_and(|sum| {
        [folder_named(&sum), made_by_an_earlier_core(&sum)]
            .iter()
            .any(|known| known == name)
    })
}

fn placed(dir: &Path, archive: &BlobId, bytes: &[u8]) -> Result<PathBuf> {
    let name = folder_of(archive);
    let folder = dir.join(&name);
    if is_whole(dir, &name) {
        return Ok(folder);
    }
    let part = tempfile::Builder::new()
        .prefix(&format!("{name}{PART}"))
        .tempdir_in(dir)
        .on(dir.display())?;
    let sum = hex::encode(archive.digest());
    archive::unpack_once(bytes, &sum, part.path(), &folder, made_a_page)?;
    Ok(folder)
}

fn made_a_page(folder: &Path) -> Result<()> {
    let packed = brotli_files_in(folder)?;
    for brotli in packed {
        unpacks(&brotli).on(brotli.display())?;
    }
    let page = folder.join(PAGE);
    match page.is_file() || brotli_of(&page).is_file() {
        true => Ok(()),
        false => Err(Error::Setup(format!("its archive holds no {PAGE}"))),
    }
}

fn brotli_files_in(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).on(folder.display())? {
        let entry = entry.on(folder.display())?;
        let path = entry.path();
        let kind = entry.file_type().on(path.display())?;
        if kind.is_symlink() {
            return Err(Error::Setup(format!(
                "its archive holds the link {}, which would serve a file of this computer",
                entry.file_name().display()
            )));
        }
        let is_brotli = path
            .extension()
            .is_some_and(|extension| extension == BROTLI);
        if kind.is_dir() {
            found.extend(brotli_files_in(&path)?);
        } else if is_brotli {
            found.push(path);
        }
    }
    Ok(found)
}

/// Where the brotli copy of a page's `file` stands.
fn brotli_of(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".");
    name.push(BROTLI);
    name.into()
}

/// What a page's `file` holds, plain or in the brotli copy an archive ships alone.
async fn read(file: &Path) -> io::Result<Vec<u8>> {
    let brotli = brotli_of(file);
    let ships_packed = !file.exists() && brotli.is_file();
    if !ships_packed {
        return tokio::fs::read(file).await;
    }
    let packed = tokio::fs::read(brotli).await?;
    let mut plain = Vec::new();
    BrotliDecoder::new(&packed[..])
        .read_to_end(&mut plain)
        .await?;
    Ok(plain)
}

fn unpacks(brotli: &Path) -> io::Result<()> {
    let packed = std::fs::File::open(brotli)?;
    let mut plain = brotli_decompressor::Decompressor::new(packed, BROTLI_BUFFER);
    io::copy(&mut plain, &mut io::sink()).map(drop)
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
            archive::removed(&entry.path());
        }
    }
}

pub(crate) fn is_web_folder(name: &str) -> bool {
    let named_by_its_sum = name
        .strip_prefix(FOLDER_PREFIX)
        .and_then(|rest| rest.split(PART).next())
        .and_then(|sum| hex::decode(sum).ok())
        .is_some_and(|digest| matches!(digest.len(), 20 | 32));
    let older = name == OLDER_FOLDER || name == OLDER_PART;
    named_by_its_sum || older
}

type Said = (StatusCode, String);

fn placed_or_said(placement: Placement) -> std::result::Result<PathBuf, Said> {
    match placement {
        Placement::Placed { folder, .. } => Ok(folder),
        Placement::Placing { page } => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!("this node is taking its web app, {page}"),
        )),
        Placement::Failed { page, reason } => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "this node has no web app: {page} was not placed: {reason}. It tries again when it next starts, or once the validators vote for another."
            ),
        )),
        Placement::Unnamed => Err((
            StatusCode::NOT_FOUND,
            "this node serves no web app: it was started with no --web folder, and no network names it one".into(),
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
    let folder = match placed_or_said(web.settled().await) {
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
    uncached(taken_from(&folder, files, Request::from_parts(parts, body)).await)
}

/// A file of the page `folder` holds, unless its reader has it as it stands there. A path names one file in one page and
/// another in the next, or none and so the index, and the page put back is the older of the two: only the tag says
/// which one a reader holds, so what it asks by a date is not heard, and a part is sent only of the file it began.
async fn taken_from<S>(folder: &Path, files: S, request: Request) -> Response
where
    S: Service<
            Request,
            Response = axum::http::Response<ServeFileSystemResponseBody>,
            Error = Infallible,
        > + Clone,
{
    let (mut asked, _) = request.into_parts();
    let held = asked.headers.remove(header::IF_NONE_MATCH);
    let begun = asked.headers.remove(header::IF_RANGE);
    asked.headers.remove(header::IF_MODIFIED_SINCE);
    asked.headers.remove(header::IF_UNMODIFIED_SINCE);
    let mut answer = tagged(folder, in_a_coding_taken(files.clone(), &asked).await);
    let of_another = begun.is_some_and(|begun| Some(&begun) != answer.headers().get(header::ETAG));
    if of_another {
        asked.headers.remove(header::RANGE);
        answer = tagged(folder, in_a_coding_taken(files, &asked).await);
    }
    match held.is_some_and(|held| names_what_is_sent(&held, &answer)) {
        true => not_modified(answer),
        false => answer,
    }
}

/// The answer with a tag of its file in place of its date: of the page's folder, which an archive's sha256 names, of
/// the date, which tells apart what a folder its owner fills held at two times, and of the coding.
fn tagged(folder: &Path, mut answer: Response) -> Response {
    let headers = answer.headers_mut();
    let Some(dated) = headers.remove(header::LAST_MODIFIED) else {
        return answer;
    };
    let page = folder.file_name().unwrap_or_default().as_encoded_bytes();
    let coding = headers.get(header::CONTENT_ENCODING);
    let coding = coding.map_or(&b""[..], HeaderValue::as_bytes);
    let sum = Sha256::digest([page, dated.as_bytes(), coding].join(&b'/'));
    let tag = format!("\"{}\"", hex::encode(&sum[..16]));
    let tag = HeaderValue::try_from(tag).expect("hex in quotes is a header's text");
    headers.insert(header::ETAG, tag);
    answer
}

/// Whether one of the tags a reader holds is the answer's. One that a server on the way marked weak (`W/`) counts: it
/// coded the file anew.
fn names_what_is_sent(held: &HeaderValue, answer: &Response) -> bool {
    let sent = answer.headers().get(header::ETAG);
    let (Some(sent), Ok(held)) = (sent, held.to_str()) else {
        return false;
    };
    let mut held = held.split(',').map(str::trim);
    held.any(|tag| tag.strip_prefix("W/").unwrap_or(tag).as_bytes() == sent.as_bytes())
}

fn not_modified(answer: Response) -> Response {
    let (mut head, _) = answer.into_parts();
    head.status = StatusCode::NOT_MODIFIED;
    for name in [
        header::ACCEPT_RANGES,
        header::CONTENT_ENCODING,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::CONTENT_TYPE,
    ] {
        head.headers.remove(name);
    }
    Response::from_parts(head, Body::empty())
}

/// A file of the page in a coding whoever asks takes. An archive ships most files as a brotli copy
/// alone, so a reader that names no brotli, as a browser does to a plain-HTTP node, is sent what that
/// copy unpacks to.
async fn in_a_coding_taken<S>(files: S, asked: &Parts) -> Response
where
    S: Service<
            Request,
            Response = axum::http::Response<ServeFileSystemResponseBody>,
            Error = Infallible,
        >,
{
    let request = Request::from_parts(asked.clone(), Body::empty());
    if codings::taken(&asked.headers, BROTLI) {
        return answered(files.oneshot(request).await);
    }
    let takes_gzip = codings::taken(&asked.headers, GZIP);
    let answer = answered(files.oneshot(asking_for_brotli(request)).await);
    let ships_packed = answer.headers().contains_key(header::CONTENT_ENCODING);
    match ships_packed {
        true => unpacked(answer, takes_gzip),
        false => answer,
    }
}

/// The same request to the files. A range it names is one of the unpacked file, so it is answered
/// whole.
fn asking_for_brotli(mut request: Request) -> Request {
    let headers = request.headers_mut();
    headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(BROTLI));
    headers.remove(header::RANGE);
    request
}

fn unpacked(answer: Response, takes_gzip: bool) -> Response {
    let (mut head, packed) = answer.into_parts();
    let packed = StreamReader::new(packed.into_data_stream().map_err(io::Error::other));
    let plain = BrotliDecoder::new(packed);
    for name in [
        header::CONTENT_ENCODING,
        header::CONTENT_LENGTH,
        header::ACCEPT_RANGES,
    ] {
        head.headers.remove(name);
    }
    if !takes_gzip {
        return Response::from_parts(
            head,
            Body::from_stream(ReaderStream::with_capacity(plain, BROTLI_BUFFER)),
        );
    }
    head.headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static(GZIP));
    let gzipped = GzipEncoder::with_quality(BufReader::new(plain), Level::Fastest);
    Response::from_parts(
        head,
        Body::from_stream(ReaderStream::with_capacity(gzipped, BROTLI_BUFFER)),
    )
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

/// The placed web app's folder, as the loader's answers read it.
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
    let folder = placed_or_said(web.settled().await)?;
    let unsaid = |why: String| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("this node's web app does not say what an artifact may load: {why}"),
        )
    };
    let policy = read(&folder.join(LOADER).join(POLICY))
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
    let served = ServeFile::new(folder.join(LOADER).join(file))
        .precompressed_br()
        .precompressed_gzip();
    taken_from(&folder, served, request).await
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

/// Its requests are told apart in a layer: a router around the node's routes would hide which of them matched.
#[derive(Clone)]
struct ArtifactHost {
    host: Arc<str>,
    loader: Router,
}

async fn by_host(
    State(ArtifactHost { host, loader }): State<ArtifactHost>,
    request: Request,
    next: Next,
) -> Response {
    let for_the_loader =
        asked_host(&request).is_some_and(|asked| asked.eq_ignore_ascii_case(&host));
    match for_the_loader {
        true => answered(loader.oneshot(request).await),
        false => next.run(request).await,
    }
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
