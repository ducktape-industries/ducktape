use std::io::Read as _;

use axum::body::Body;
use axum::extract::MatchedPath;
use axum::http::HeaderName;
use axum::routing::post;

use super::*;

const PACKED_POLICY: &str = "default-src 'self'; object-src 'none'";

fn pairing() -> Pairing {
    let settings = ArtifactSettings {
        origin: Some("https://artifact.example.org".into()),
        pages: vec![
            "https://example.org".into(),
            "https://pond.example.org/".into(),
        ],
    };
    Pairing::of(&settings).unwrap().unwrap()
}

struct Answer {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn asked(router: &Router, host: &str, path: &str) -> Answer {
    asked_with(router, path, &[(header::HOST, host)]).await
}

async fn asked_with(router: &Router, path: &str, headers: &[(HeaderName, &str)]) -> Answer {
    let mut request = Request::builder().uri(path);
    for (name, value) in headers {
        request = request.header(name, *value);
    }
    let request = request.body(Body::empty()).unwrap();
    let answer = router.clone().oneshot(request).await.unwrap();
    let status = answer.status();
    let headers = answer.headers().clone();
    let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Answer {
        status,
        headers,
        body,
    }
}

fn built_page() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(PAGE), "the page").unwrap();
    std::fs::write(dir.path().join("app.js"), "the script").unwrap();
    std::fs::create_dir(dir.path().join(LOADER)).unwrap();
    std::fs::write(dir.path().join(LOADER).join(PAGE), "the loader").unwrap();
    std::fs::write(dir.path().join(LOADER).join(WORKER), "the loader's worker").unwrap();
    std::fs::write(dir.path().join(LOADER).join(POLICY), PACKED_POLICY).unwrap();
    dir
}

fn packed(files: &[(&str, &str)]) -> Vec<u8> {
    archived(files.iter().map(|(path, text)| (*path, text.as_bytes())))
}

fn archived<'a>(files: impl Iterator<Item = (&'a str, &'a [u8])>) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (path, bytes) in files {
        let mut head = tar::Header::new_gnu();
        head.set_size(bytes.len() as u64);
        head.set_mode(0o644);
        head.set_cksum();
        tar.append_data(&mut head, path, bytes).unwrap();
    }
    zstd::encode_all(&tar.into_inner().unwrap()[..], 0).unwrap()
}

const THE_PAGE: &str = "the page, in brotli alone";
const THE_SCRIPT: &str = "the script, in brotli alone";
const THE_LOADER: &str = "the loader, in brotli alone";
const THE_NOTE: &str = "a note that ships as it is";

/// A web app as its archive ships it: brotli copies, and what goes as it is.
fn shipped() -> Vec<u8> {
    let files = [
        ("index.html.br", brotli(THE_PAGE)),
        ("lib/app.js.br", brotli(THE_SCRIPT)),
        ("artifact/index.html.br", brotli(THE_LOADER)),
        ("artifact/policy.br", brotli(PACKED_POLICY)),
        ("plain.txt", THE_NOTE.into()),
    ];
    archived(files.iter().map(|(path, bytes)| (*path, &bytes[..])))
}

fn brotli(text: &str) -> Vec<u8> {
    let stored = (text.len() as u32 - 1) << 4 | 1 << 20;
    let mut stream = stored.to_le_bytes()[..3].to_vec();
    stream.extend_from_slice(text.as_bytes());
    stream.push(3);
    stream
}

fn gunzipped(packed: &[u8]) -> String {
    let mut text = String::new();
    flate2::read::GzDecoder::new(packed)
        .read_to_string(&mut text)
        .unwrap();
    text
}

fn placed_at(folder: &Path, page: &str) -> Placement {
    Placement::Placed {
        folder: folder.to_path_buf(),
        page: page.to_owned(),
    }
}

fn serving(folder: &Path, pairing: Option<Pairing>) -> Web {
    Web::of(placed_at(folder, "the one under test"), pairing)
}

fn archive(byte: u8) -> BlobId {
    BlobId::Sha256([byte; 32])
}

#[tokio::test]
async fn a_placed_page_answers_beneath_app_and_sends_the_root_and_app_there() {
    let built = built_page();
    let served = serving(built.path(), None).served(Router::new());
    let sent = [
        ("/", "/app/"),
        ("/app", "/app/"),
        ("/?renderer=webgl", "/app/?renderer=webgl"),
        ("/app?renderer=webgl", "/app/?renderer=webgl"),
    ];
    for (path, to) in sent {
        let answer = asked(&served, "pond.example.org", path).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{path}");
        assert_eq!(answer.headers[header::LOCATION], to, "{path}");
        assert_eq!(answer.headers[header::CACHE_CONTROL], "no-cache", "{path}");
    }
    let pages = [
        ("/app/", "the page"),
        ("/app/app.js", "the script"),
        ("/app/duckpond/chat/room", "the page"),
    ];
    for (path, body) in pages {
        let answer = asked(&served, "pond.example.org", path).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert_eq!(answer.text(), body, "{path}");
        assert_eq!(answer.headers[header::CACHE_CONTROL], "no-cache", "{path}");
    }
    let loader = asked(&served, "pond.example.org", "/app/artifact/index.html").await;
    assert_eq!(loader.status, StatusCode::NOT_FOUND);
    assert_eq!(loader.headers[header::CACHE_CONTROL], "no-cache");
}

#[tokio::test]
async fn a_page_on_its_way_is_answered_once_it_is_placed_or_refused() {
    let built = built_page();
    let page = "the one the vote names";
    let asks = [
        ("pond.example.org", "/app/", "the page"),
        ("artifact.example.org", "/", "the loader"),
    ];
    for (host, path, body) in asks {
        let on_its_way = Placement::Placing { page: page.into() };
        let web = Web::of(on_its_way.clone(), Some(pairing()));
        let served = web.served(Router::new());
        let places = async { web.serves(built.path().to_path_buf(), page.to_owned()) };
        let (answer, ()) = tokio::join!(asked(&served, host, path), places);
        assert_eq!(answer.status, StatusCode::OK, "{host}");
        assert_eq!(answer.text(), body, "{host}");
        let web = Web::of(on_its_way, Some(pairing()));
        let served = web.served(Router::new());
        let refuses = async { web.gives_up("no node holds it") };
        let (answer, ()) = tokio::join!(asked(&served, host, path), refuses);
        assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE, "{host}");
        assert!(
            answer.text().contains("no node holds it"),
            "{}",
            answer.text()
        );
    }
}

#[tokio::test]
async fn a_page_not_placed_says_why_on_every_path() {
    let page = "the one the vote names";
    let failed = Placement::Failed {
        page: page.into(),
        reason: "its bytes are refused".into(),
    };
    let failed = Web::of(failed, None).served(Router::new());
    let answer = asked(&failed, "pond.example.org", "/app/").await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(answer.text().contains(page), "{}", answer.text());
    assert!(answer.text().contains("are refused"), "{}", answer.text());
    assert_eq!(answer.headers[header::CACHE_CONTROL], "no-cache");
    let unnamed = Web::unnamed().served(Router::new());
    let answer = asked(&unnamed, "pond.example.org", "/app/").await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_artifact_host_is_answered_by_its_loader_alone() {
    let built = built_page();
    let api = Router::new()
        .route("/v1/status", get(|| async { "status" }))
        .route("/v1/submit", post(|| async { "submitted" }));
    let served = serving(built.path(), Some(pairing())).served(api);
    let loader = [
        ("/", "the loader"),
        ("/index.html", "the loader"),
        ("/sw.js", "the loader's worker"),
    ];
    for (path, body) in loader {
        let answer = asked(&served, "artifact.example.org", path).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert_eq!(answer.text(), body, "{path}");
        assert_eq!(
            answer.headers[header::CONTENT_SECURITY_POLICY],
            PACKED_POLICY,
            "{path}"
        );
        assert_eq!(answer.headers[header::CACHE_CONTROL], "no-cache", "{path}");
    }
    let pages = asked(&served, "Artifact.Example.org", "/pages").await;
    assert_eq!(pages.status, StatusCode::OK);
    assert_eq!(
        pages.text(),
        r#"["https://example.org","https://pond.example.org"]"#
    );
    for path in [
        "/v1/status",
        "/v1/submit",
        "/app",
        "/app/app.js",
        "/manifest.json",
    ] {
        let answer = asked(&served, "artifact.example.org", path).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(
            answer.headers[header::CONTENT_SECURITY_POLICY],
            PACKED_POLICY,
            "{path}"
        );
    }
    let status = asked(&served, "pond.example.org", "/v1/status").await;
    assert_eq!(
        (status.status, status.text()),
        (StatusCode::OK, "status".into())
    );
    let page = asked(&served, "pond.example.org", "/app/").await;
    assert_eq!(page.text(), "the page");
}

#[tokio::test]
async fn what_is_laid_around_a_paired_nodes_routes_reads_which_of_them_a_request_matched() {
    async fn matched(request: Request, _: Next) -> String {
        let route = request.extensions().get::<MatchedPath>();
        route.map_or("none", MatchedPath::as_str).to_owned()
    }
    let api = Router::new().route("/v1/blocks/{height}", get(|| async { "a block" }));
    let paired = Web::of(Placement::Unnamed, Some(pairing())).served(api);
    let around = paired.layer(middleware::from_fn(matched));
    let asks = [
        ("/v1/blocks/7", "/v1/blocks/{height}"),
        ("/app/app.js", "/app/{*path}"),
        ("/else", "none"),
    ];
    for (path, route) in asks {
        let answer = asked(&around, "pond.example.org", path).await;
        assert_eq!(answer.text(), route, "{path}");
    }
}

#[tokio::test]
async fn an_artifact_host_with_no_policy_to_send_serves_nothing_of_the_loader() {
    let unsaid = built_page();
    std::fs::remove_file(unsaid.path().join(LOADER).join(POLICY)).unwrap();
    let blank = built_page();
    std::fs::write(blank.path().join(LOADER).join(POLICY), "\n").unwrap();
    let placements = [
        Placement::Unnamed,
        placed_at(unsaid.path(), "the one that says nothing"),
        placed_at(blank.path(), "the one that says it blank"),
    ];
    for placement in placements {
        let served = Web::of(placement, Some(pairing())).served(Router::new());
        for path in ["/", "/sw.js", "/pages", "/else"] {
            let answer = asked(&served, "artifact.example.org", path).await;
            assert!(!answer.status.is_success(), "{path}");
            assert_eq!(
                answer.headers[header::CONTENT_SECURITY_POLICY],
                NOTHING_LOADS,
                "{path}"
            );
        }
    }
}

#[tokio::test]
async fn a_page_placed_while_the_node_runs_brings_its_own_policy() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let web = Web::start(&workspace, None, Some(pairing()));
    let served = web.served(Router::new());
    for (byte, policy) in [(1, "default-src 'self'"), (2, PACKED_POLICY)] {
        let page = packed(&[
            (PAGE, "the page"),
            ("artifact/index.html", "the loader"),
            ("artifact/policy", policy),
        ]);
        web.place(archive(byte), page, "the one under test").await;
        let answer = asked(&served, "artifact.example.org", "/").await;
        assert_eq!(answer.text(), "the loader");
        assert_eq!(answer.headers[header::CONTENT_SECURITY_POLICY], policy);
    }
}

#[tokio::test]
async fn the_node_announces_its_pairing_or_none() {
    let paired = Web::of(Placement::Unnamed, Some(pairing())).served(Router::new());
    let answer = asked(&paired, "pond.example.org", route::ARTIFACT).await;
    assert_eq!(answer.status, StatusCode::OK);
    let announced: Option<Artifact> = abi::decode(&answer.body).unwrap();
    assert_eq!(announced.as_ref(), Some(pairing().artifact()));
    let unpaired = Web::unnamed().served(Router::new());
    let answer = asked(&unpaired, "pond.example.org", route::ARTIFACT).await;
    assert_eq!(abi::decode::<Option<Artifact>>(&answer.body).unwrap(), None);
}

#[test]
fn a_pairing_holds_origins_alone_and_refuses_either_half_without_the_other() {
    assert_eq!(Pairing::of(&ArtifactSettings::default()).unwrap(), None);
    let paired = pairing();
    assert_eq!(paired.artifact().origin, "https://artifact.example.org");
    assert_eq!(paired.host, "artifact.example.org");
    let local = ArtifactSettings {
        origin: Some("http://Artifact.localhost:8844".into()),
        pages: vec!["http://localhost:8844".into()],
    };
    assert_eq!(
        Pairing::of(&local).unwrap().unwrap().host,
        "artifact.localhost:8844"
    );
    let page = || vec!["https://example.org".to_string()];
    let refused = [
        ArtifactSettings {
            origin: None,
            pages: page(),
        },
        ArtifactSettings {
            origin: Some("https://artifact.example.org".into()),
            pages: vec![],
        },
        ArtifactSettings {
            origin: Some("https://artifact.example.org/loader".into()),
            pages: page(),
        },
        ArtifactSettings {
            origin: Some("ftp://artifact.example.org".into()),
            pages: page(),
        },
        ArtifactSettings {
            origin: Some("https://artifact.example.org".into()),
            pages: vec!["https://example.org/app".into()],
        },
        ArtifactSettings {
            origin: Some("https://example.org".into()),
            pages: page(),
        },
    ];
    for settings in refused {
        assert!(Pairing::of(&settings).is_err(), "{settings:?}");
    }
}

#[test]
fn flags_name_the_pairing_over_the_file() {
    let file = ArtifactSettings {
        origin: Some("https://a.example.org".into()),
        pages: vec!["https://example.org".into()],
    };
    let flags = ArtifactSettings {
        origin: Some("https://b.example.org".into()),
        pages: vec![],
    };
    let over = ArtifactSettings {
        origin: Some("https://b.example.org".into()),
        pages: vec!["https://example.org".into()],
    };
    assert_eq!(flags.over(file.clone()), over);
    assert_eq!(ArtifactSettings::default().over(file.clone()), file);
}

#[test]
fn a_folder_page_is_placed_from_the_start_and_the_home_keeps_no_older_web_folder() {
    let home = tempfile::tempdir().unwrap();
    let older = home.path().join(folder_of(&archive(1)));
    let half = home
        .path()
        .join(format!("{}.partx", folder_of(&archive(2))));
    std::fs::create_dir_all(&older).unwrap();
    std::fs::create_dir_all(&half).unwrap();
    std::fs::create_dir_all(home.path().join(OLDER_FOLDER)).unwrap();
    std::fs::create_dir_all(home.path().join("web-notes")).unwrap();
    let built = built_page();
    let workspace = Workspace::at(home.path().to_path_buf());
    let web = Web::start(&workspace, Some(built.path()), None);
    let page = format!("the folder {} this node was given", built.path().display());
    assert_eq!(web.placement(), placed_at(built.path(), &page));
    assert!(!web.takes_archives());
    assert!(!older.exists());
    assert!(!half.exists());
    assert!(!home.path().join(OLDER_FOLDER).exists());
    assert!(home.path().join("web-notes").exists());
}

#[tokio::test]
async fn an_archive_is_placed_as_it_ships_and_a_later_start_serves_it() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let bytes = shipped();
    let web = Web::start(&workspace, None, None);
    assert_eq!(web.placement(), Placement::Unnamed);
    web.awaits("the first");
    let first = Placement::Placing {
        page: "the first".into(),
    };
    assert_eq!(web.placement(), first);
    web.place(archive(7), bytes, "the first").await;
    let folder = home.path().join(folder_of(&archive(7)));
    assert_eq!(web.placement(), placed_at(&folder, "the first"));
    for file in ["index.html", "lib/app.js"] {
        assert!(folder.join(format!("{file}.br")).is_file());
        assert!(!folder.join(file).exists());
        assert!(!folder.join(format!("{file}.gz")).exists());
    }
    let again = Web::start(&workspace, None, None);
    let before = placed_at(&folder, "the one this node served before");
    assert_eq!(again.placement(), before);
    assert!(!again.keeps(&archive(8), "the vote's"));
    assert_eq!(again.placement(), before);
    assert!(again.keeps(&archive(7), "the vote's"));
    assert_eq!(again.placement(), placed_at(&folder, "the vote's"));
}

#[tokio::test]
async fn whoever_asks_is_sent_a_file_in_a_coding_they_take() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let web = Web::start(&workspace, None, Some(pairing()));
    web.place(archive(7), shipped(), "the first").await;
    let served = web.served(Router::new());
    let files = [
        ("/app/", THE_PAGE),
        ("/app/a/view", THE_PAGE),
        ("/app/lib/app.js", THE_SCRIPT),
        ("/app/plain.txt", THE_NOTE),
    ];
    for (path, text) in files {
        let ships_packed = path != "/app/plain.txt";
        let brotli_sent = asked_with(&served, path, &[(header::ACCEPT_ENCODING, "gzip, br")]).await;
        match ships_packed {
            true => {
                assert_eq!(brotli_sent.headers[header::CONTENT_ENCODING], "br");
                assert_eq!(brotli_sent.body, brotli(text));
            }
            false => assert_eq!(brotli_sent.text(), text),
        }
        for taken in ["gzip, deflate", "gzip, br;q=0"] {
            let gzipped = asked_with(&served, path, &[(header::ACCEPT_ENCODING, taken)]).await;
            match ships_packed {
                true => {
                    assert_eq!(gzipped.headers[header::CONTENT_ENCODING], "gzip");
                    assert_eq!(gunzipped(&gzipped.body), text);
                }
                false => assert_eq!(gzipped.text(), text),
            }
        }
        let ranged = [(header::RANGE, "bytes=2-3")];
        for headers in [&[][..], &ranged[..]] {
            let plain = asked_with(&served, path, headers).await;
            assert_eq!(plain.status, StatusCode::OK);
            assert_eq!(plain.headers.get(header::CONTENT_ENCODING), None);
            assert_eq!(plain.text(), text);
        }
    }
    let host = pairing().host;
    let loader = asked(&served, &host, "/").await;
    assert_eq!(loader.text(), THE_LOADER);
    let policy = &loader.headers[header::CONTENT_SECURITY_POLICY];
    assert_eq!(policy, PACKED_POLICY);
}

/// What a browser holds of an answer, asked again as it asks: by the tag, or by the date where a node sent one.
fn asked_again(held: &Answer) -> Vec<(HeaderName, &str)> {
    let told = [
        (header::IF_NONE_MATCH, header::ETAG),
        (header::IF_MODIFIED_SINCE, header::LAST_MODIFIED),
    ];
    let told = told.into_iter().filter_map(|(asks, name)| {
        let told = held.headers.get(name)?;
        Some((asks, told.to_str().unwrap()))
    });
    told.collect()
}

/// A page whose every file says which page it is, packed as of `at`.
fn dated(says: &str, script: &str, at: u64) -> Vec<u8> {
    let files = [
        (PAGE, says),
        (script, says),
        ("artifact/index.html", says),
        ("artifact/policy", PACKED_POLICY),
    ];
    let mut tar = tar::Builder::new(Vec::new());
    for (path, text) in files {
        let mut head = tar::Header::new_gnu();
        head.set_size(text.len() as u64);
        head.set_mode(0o644);
        head.set_mtime(at);
        tar.append_data(&mut head, path, text.as_bytes()).unwrap();
    }
    zstd::encode_all(&tar.into_inner().unwrap()[..], 0).unwrap()
}

#[tokio::test]
async fn a_browser_that_holds_a_file_of_a_page_taken_back_is_sent_the_one_served_now() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let web = Web::start(&workspace, None, Some(pairing()));
    let served = web.served(Router::new());
    let older = dated("the older page", "older.js", 1_000_000);
    let newer = dated("the newer page", "newer.js", 2_000_000);
    let host = pairing().host;
    let addresses = [
        ("pond.example.org", "/app/"),
        ("pond.example.org", "/app/older.js"),
        ("pond.example.org", "/app/newer.js"),
        (host.as_str(), "/"),
    ];
    web.place(archive(1), older.clone(), "the older").await;
    web.place(archive(2), newer, "the newer").await;
    let mut held = Vec::new();
    for (host, path) in addresses {
        let answer = asked(&served, host, path).await;
        assert_eq!(answer.text(), "the newer page", "{path}");
        let mut asks = asked_again(&answer);
        asks.push((header::HOST, host));
        let unchanged = asked_with(&served, path, &asks).await;
        assert_eq!(unchanged.status, StatusCode::NOT_MODIFIED, "{path}");
        assert_eq!(unchanged.body, b"", "{path}");
        assert_eq!(unchanged.headers[header::CACHE_CONTROL], "no-cache");
        held.push((host, path, answer));
    }
    web.place(archive(1), older, "the older again").await;
    for (host, path, answer) in &held {
        let mut asks = asked_again(answer);
        asks.push((header::HOST, host));
        let sent = asked_with(&served, path, &asks).await;
        assert_eq!(sent.status, StatusCode::OK, "{path}");
        assert_eq!(sent.text(), "the older page", "{path}");
    }
    let of_an_earlier_core = [(header::IF_MODIFIED_SINCE, "Sat, 24 Jan 1970 03:33:20 GMT")];
    let sent = asked_with(&served, "/app/", &of_an_earlier_core).await;
    assert_eq!(sent.text(), "the older page");
}

#[tokio::test]
async fn each_coding_of_a_file_has_its_tag_and_a_reader_that_holds_it_is_sent_nothing() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let web = Web::start(&workspace, None, None);
    web.place(archive(7), shipped(), "the first").await;
    let served = web.served(Router::new());
    let mut tags = std::collections::BTreeSet::new();
    for coding in ["br", "gzip", "identity"] {
        let takes = (header::ACCEPT_ENCODING, coding);
        let sent = asked_with(&served, "/app/", std::slice::from_ref(&takes)).await;
        let tag = sent.headers[header::ETAG].to_str().unwrap();
        let weakened = format!("\"another\", W/{tag}");
        for held in [tag, weakened.as_str()] {
            let asks = [takes.clone(), (header::IF_NONE_MATCH, held)];
            let unchanged = asked_with(&served, "/app/", &asks).await;
            assert_eq!(unchanged.status, StatusCode::NOT_MODIFIED, "{coding}");
            assert_eq!(unchanged.headers.get(header::CONTENT_ENCODING), None);
            assert_eq!(unchanged.headers[header::ETAG], tag);
        }
        assert!(tags.insert(tag.to_owned()), "{coding}");
    }
}

#[tokio::test]
async fn the_rest_of_a_file_is_sent_only_to_a_reader_that_began_the_same_one() {
    let built = built_page();
    let served = serving(built.path(), None).served(Router::new());
    let takes = (header::ACCEPT_ENCODING, "br");
    let began = asked_with(&served, "/app/app.js", std::slice::from_ref(&takes)).await;
    let tag = began.headers[header::ETAG].to_str().unwrap();
    let rest = [takes, (header::RANGE, "bytes=4-")];
    let same = [&rest[..], &[(header::IF_RANGE, tag)]].concat();
    let same = asked_with(&served, "/app/app.js", &same).await;
    assert_eq!(same.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(same.text(), "script");
    for another in ["\"another\"", "Fri, 01 Jan 2100 00:00:00 GMT"] {
        let another = [&rest[..], &[(header::IF_RANGE, another)]].concat();
        let whole = asked_with(&served, "/app/app.js", &another).await;
        assert_eq!(whole.status, StatusCode::OK);
        assert_eq!(whole.text(), "the script");
    }
}

#[tokio::test]
async fn a_page_an_earlier_core_placed_is_served_until_the_same_one_is_placed_as_it_ships() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let sum = hex::encode(archive(7).digest());
    let earlier = home.path().join(made_by_an_earlier_core(&sum));
    std::fs::create_dir(&earlier).unwrap();
    for (name, text) in [(".sha256", sum.as_str()), (PAGE, "the page it made")] {
        std::fs::write(earlier.join(name), text).unwrap();
    }
    let web = Web::start(&workspace, None, None);
    let served = web.served(Router::new());
    assert_eq!(
        asked(&served, "h", "/app/").await.text(),
        "the page it made"
    );
    assert!(!web.keeps(&archive(7), "the vote's"));
    web.place(archive(7), shipped(), "the vote's").await;
    assert_eq!(asked(&served, "h", "/app/").await.text(), THE_PAGE);
    assert!(!earlier.exists());
}

#[test]
fn an_earlier_core_takes_the_folder_for_an_older_page_and_places_its_own() {
    let home = tempfile::tempdir().unwrap();
    let folder = placed(home.path(), &archive(7), &shipped()).unwrap();
    let name = folder.file_name().unwrap().to_str().unwrap();
    let kept = archive::unpacked(home.path(), name).unwrap();
    assert_eq!(kept, hex::encode(archive(7).digest()));
    assert_ne!(name, made_by_an_earlier_core(&kept));
    assert!(is_web_folder(name));
}

#[tokio::test]
async fn a_page_stays_up_until_the_next_one_is_placed_whole() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let web = Web::start(&workspace, None, None);
    let first = home.path().join(folder_of(&archive(1)));
    let page = packed(&[(PAGE, "the first page")]);
    web.place(archive(1), page, "the first").await;
    let mut linked = tar::Builder::new(Vec::new());
    let mut head = tar::Header::new_gnu();
    head.set_entry_type(tar::EntryType::Symlink);
    head.set_size(0);
    linked.append_link(&mut head, PAGE, "/etc/hosts").unwrap();
    let linked = zstd::encode_all(&linked.into_inner().unwrap()[..], 0).unwrap();
    let bad = [
        b"no archive".to_vec(),
        packed(&[("app.js", "a script and no page")]),
        packed(&[("index.html.br", "no brotli")]),
        linked,
    ];
    for bytes in bad {
        web.awaits("the bad one");
        web.place(archive(2), bytes, "the bad one").await;
        assert_eq!(web.placement(), placed_at(&first, "the first"));
        assert!(!home.path().join(folder_of(&archive(2))).exists());
    }
    web.lacks("the bad one", "no node holds it");
    assert_eq!(web.placement(), placed_at(&first, "the first"));
    web.gives_up("nobody places it any more");
    assert_eq!(web.placement(), placed_at(&first, "the first"));
    let page = packed(&[(PAGE, "the second page")]);
    web.place(archive(2), page, "the second").await;
    let second = home.path().join(folder_of(&archive(2)));
    assert_eq!(web.placement(), placed_at(&second, "the second"));
    assert!(!first.exists());
}

#[tokio::test]
async fn the_page_being_served_is_never_the_one_that_goes() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let web = Web::start(&workspace, None, None);
    let page = packed(&[(PAGE, "the first page")]);
    web.place(archive(1), page, "the first").await;
    let page = packed(&[(PAGE, "the second page")]);
    let second = placed(home.path(), &archive(2), &page).unwrap();
    web.leaves_the_rest(home.path());
    assert!(home.path().join(folder_of(&archive(1))).exists());
    assert!(!second.exists());
}

#[tokio::test]
async fn a_node_with_no_page_says_which_one_it_could_not_place_and_why() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let web = Web::start(&workspace, None, None);
    let bytes = packed(&[("app.js", "a script and no page")]);
    web.place(archive(2), bytes, "the bad one").await;
    let served = web.served(Router::new());
    let answer = asked(&served, "pond.example.org", "/app/").await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    let said = answer.text();
    assert!(said.contains("the bad one"), "{said}");
    assert!(said.contains("holds no index.html"), "{said}");
}

#[tokio::test]
async fn the_page_keeps_the_routes_fallback_for_every_path_and_method_it_does_not_take() {
    let built = built_page();
    let routes = Router::new().fallback(|| async { (StatusCode::NOT_FOUND, "unrouted") });
    let served = serving(built.path(), None).served(routes);
    let root = asked(&served, "pond.example.org", "/").await;
    assert_eq!(root.status, StatusCode::SEE_OTHER);
    assert_eq!(root.headers[header::LOCATION], "/app/");
    let page = asked(&served, "pond.example.org", "/app/").await;
    assert_eq!(page.status, StatusCode::OK);
    assert_eq!(page.text(), "the page");
    let unrouted = asked(&served, "pond.example.org", "/v1/nothing").await;
    assert_eq!(unrouted.status, StatusCode::NOT_FOUND);
    assert_eq!(unrouted.text(), "unrouted");
    let asks = [
        (axum::http::Method::HEAD, "/app/", StatusCode::OK),
        (
            axum::http::Method::POST,
            "/v1/nothing",
            StatusCode::NOT_FOUND,
        ),
        (
            axum::http::Method::POST,
            "/app/",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
    ];
    for (method, path, status) in asks {
        let request = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, "pond.example.org")
            .body(Body::empty())
            .unwrap();
        let answer = served.clone().oneshot(request).await.unwrap();
        assert_eq!(answer.status(), status, "{method} {path}");
    }
}
