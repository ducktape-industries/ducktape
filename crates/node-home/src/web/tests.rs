use axum::body::Body;
use sha2::Digest as _;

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
    let request = Request::builder()
        .uri(path)
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap();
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

async fn served_at(bytes: Vec<u8>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route("/web.tar.zst", get(move || async move { bytes }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/web.tar.zst")
}

async fn settled(web: &Web) -> Placement {
    let mut told = web.placement.subscribe();
    let settled = told
        .wait_for(|placement| !matches!(placement, Placement::Placing { .. }))
        .await
        .unwrap();
    settled.clone()
}

#[tokio::test]
async fn a_placed_page_answers_beneath_app_and_sends_the_root_and_app_there() {
    let built = built_page();
    let served = Web::of(Placement::Placed(built.path().to_path_buf()), None).served(Router::new());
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
async fn a_page_not_placed_says_why_on_every_path() {
    let url = "https://dl.example.org/web-1.tar.zst";
    let placing = Web::of(Placement::Placing { url: url.into() }, None).served(Router::new());
    let answer = asked(&placing, "pond.example.org", "/app/app.js").await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(answer.text().contains(url), "{}", answer.text());
    assert_eq!(answer.headers[header::CACHE_CONTROL], "no-cache");
    let failed = Placement::Failed {
        url: url.into(),
        reason: "the web app files at it are refused".into(),
    };
    let failed = Web::of(failed, None).served(Router::new());
    let answer = asked(&failed, "pond.example.org", "/app/").await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(answer.text().contains("are refused"), "{}", answer.text());
    let unnamed = Web::unnamed().served(Router::new());
    let answer = asked(&unnamed, "pond.example.org", "/app/").await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_artifact_host_is_answered_by_its_loader_alone() {
    let built = built_page();
    let api = Router::new().route("/v1/status", get(|| async { "status" }));
    let served = Web::of(
        Placement::Placed(built.path().to_path_buf()),
        Some(pairing()),
    )
    .served(api);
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
    for path in ["/v1/status", "/app", "/app/app.js", "/manifest.json"] {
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
async fn an_artifact_host_with_no_policy_to_send_serves_nothing_of_the_loader() {
    let unsaid = built_page();
    std::fs::remove_file(unsaid.path().join(LOADER).join(POLICY)).unwrap();
    let blank = built_page();
    std::fs::write(blank.path().join(LOADER).join(POLICY), "\n").unwrap();
    let placements = [
        Placement::Unnamed,
        Placement::Placed(unsaid.path().to_path_buf()),
        Placement::Placed(blank.path().to_path_buf()),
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
    let older = home.path().join(folder_of(&[1; 32]));
    std::fs::create_dir_all(&older).unwrap();
    std::fs::create_dir_all(home.path().join(OLDER_FOLDER)).unwrap();
    std::fs::create_dir_all(home.path().join("web-notes")).unwrap();
    let built = built_page();
    let workspace = Workspace::at(home.path().to_path_buf());
    let web = Web::start(
        &workspace,
        Some(&Page::Folder(built.path().to_path_buf())),
        None,
    );
    assert_eq!(
        web.placement(),
        Placement::Placed(built.path().to_path_buf())
    );
    assert!(!older.exists());
    assert!(!home.path().join(OLDER_FOLDER).exists());
    assert!(home.path().join("web-notes").exists());
}

#[tokio::test]
async fn an_archive_is_fetched_beside_the_start_checked_and_placed_in_the_folder_its_sum_names() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let older = home.path().join(folder_of(&[1; 32]));
    std::fs::create_dir_all(&older).unwrap();
    let bytes = packed(&[("index.html", "the page")]);
    let sha256: [u8; 32] = sha2::Sha256::digest(&bytes).into();
    let url = served_at(bytes).await;
    let page = Page::Archive {
        url: url.clone(),
        sha256,
    };
    let web = Web::start(&workspace, Some(&page), None);
    assert_eq!(web.placement(), Placement::Placing { url });
    let folder = home.path().join(folder_of(&sha256));
    assert_eq!(settled(&web).await, Placement::Placed(folder.clone()));
    assert_eq!(
        std::fs::read_to_string(folder.join(PAGE)).unwrap(),
        "the page"
    );
    assert!(!older.exists());
    let unreachable = Page::Archive {
        url: "http://127.0.0.1:1/web.tar.zst".into(),
        sha256,
    };
    let again = Web::start(&workspace, Some(&unreachable), None);
    assert_eq!(again.placement(), Placement::Placed(folder));
}

#[tokio::test]
async fn an_archive_whose_bytes_are_not_the_ones_named_is_not_placed_and_says_why() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let url = served_at(packed(&[("index.html", "the page")])).await;
    let page = Page::Archive {
        url: url.clone(),
        sha256: [7; 32],
    };
    let web = Web::start(&workspace, Some(&page), None);
    let Placement::Failed { url: from, reason } = settled(&web).await else {
        panic!("bytes of another sum are not placed");
    };
    assert_eq!(from, url);
    assert!(
        reason.contains("are not the ones this build names"),
        "{reason}"
    );
    assert!(!home.path().join(folder_of(&[7; 32])).exists());
}

#[tokio::test]
async fn an_archive_not_reached_is_not_placed_and_says_why() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(home.path().to_path_buf());
    let url = "http://127.0.0.1:1/web.tar.zst".to_string();
    let page = Page::Archive {
        url: url.clone(),
        sha256: [7; 32],
    };
    let web = Web::start(&workspace, Some(&page), None);
    let Placement::Failed { url: from, reason } = settled(&web).await else {
        panic!("an archive not reached is not placed");
    };
    assert_eq!(from, url);
    assert!(reason.contains("not reached"), "{reason}");
}

#[tokio::test]
async fn the_page_keeps_the_routes_fallback_for_every_path_and_method_it_does_not_take() {
    let built = built_page();
    let routes = Router::new().fallback(|| async { (StatusCode::NOT_FOUND, "unrouted") });
    let served = Web::of(Placement::Placed(built.path().to_path_buf()), None).served(routes);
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
