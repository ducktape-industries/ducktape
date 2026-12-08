// Blobs a joined node fills from its source or a block fetches, and the files the fill keeps.

use super::*;

mod recovery;

fn put_part(body: &[u8]) -> Step {
    Step::Op(HostOp::BlobPutAlone {
        hash: HashKind::Sha256,
        kind: "part".into(),
        body: body.to_vec(),
    })
}

struct Gated {
    source: Client,
    read: StdMutex<Option<oneshot::Sender<()>>>,
    gate: futures::lock::Mutex<Option<oneshot::Receiver<()>>>,
}

async fn gated_blobs(
    axum::extract::State(gated): axum::extract::State<Arc<Gated>>,
    body: axum::body::Bytes,
) -> Vec<u8> {
    let ids: Vec<BlobId> = abi::decode(&body).unwrap();
    let answers = gated.source.blobs(&ids).await.unwrap();
    if let Some(read) = gated.read.lock().unwrap().take() {
        read.send(()).unwrap();
    }
    if let Some(gate) = gated.gate.lock().await.take() {
        gate.await.unwrap();
    }
    abi::encode(&answers)
}

fn cpus_in(status: &str) -> Vec<usize> {
    let listed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .unwrap();
    noded::CpuList::parse(listed.trim())
        .unwrap()
        .cpus()
        .to_vec()
}

fn an_rpc_cpu() -> Option<Vec<usize>> {
    let status = std::fs::read_to_string("/proc/thread-self/status").ok()?;
    let cpus = cpus_in(&status);
    let several = cpus.len() > 1;
    several.then(|| vec![cpus[cpus.len() - 1]])
}

fn rpc_on(cpus: &Option<Vec<usize>>) -> LoadConfig {
    LoadConfig {
        rpc_cpus: cpus.clone(),
        ..LoadConfig::default()
    }
}

fn tidy_threads_cpus() -> Vec<Vec<usize>> {
    let mut placed = Vec::new();
    for task in std::fs::read_dir("/proc/self/task").unwrap() {
        let task = task.unwrap().path();
        let Ok(name) = std::fs::read_to_string(task.join("comm")) else {
            continue;
        };
        if name.trim() != "blob-tidy" {
            continue;
        }
        let Ok(status) = std::fs::read_to_string(task.join("status")) else {
            continue;
        };
        placed.push(cpus_in(&status));
    }
    placed
}

async fn put_lost(client: &Client, alice: &ed25519::PrivateKey) {
    reach(client, 1).await;
    let mut changes = client.changes("probe").await.unwrap();
    let put = frame(client, alice, vec![put_part(b"lost"), set(b"put", b"1")]).await;
    client.submit(put, Preconfirm::Off).await.unwrap();
    landed(&mut changes, &[b"put"]).await;
}

async fn read_then_released(client: &Client, alice: &ed25519::PrivateKey, lost: BlobId) -> u64 {
    let mut changes = client.changes("probe").await.unwrap();
    let steps = vec![Step::Op(HostOp::BlobGet(lost)), set(b"read", b"1")];
    let get = frame(client, alice, steps).await;
    client.submit(get, Preconfirm::Off).await.unwrap();
    let read = landed(&mut changes, &[b"read"]).await[0];
    let steps = vec![Step::Op(HostOp::BlobRelease(lost)), set(b"released", b"1")];
    let release = frame(client, alice, steps).await;
    client.submit(release, Preconfirm::Off).await.unwrap();
    landed(&mut changes, &[b"released"]).await;
    let later = frame(client, alice, vec![set(b"later", b"1")]).await;
    client.submit(later, Preconfirm::Off).await.unwrap();
    landed(&mut changes, &[b"later"]).await;
    assert_eq!(
        client.blobs(&[lost]).await.unwrap(),
        [None],
        "the source no longer serves the released part"
    );
    read
}

async fn filled(client: &Client) -> bool {
    let logs = client.logs().await.unwrap();
    logs.iter().any(|line| line.contains("blobs_filled"))
}

#[test]
fn a_joined_node_fills_its_blobs_from_its_source_and_keeps_none_released_on_the_way() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seats: Vec<Seat> = (0..4)
        .map(|i| Seat::new(root.path(), &format!("n{i}")))
        .collect();
    let founding = founding(root.path(), &seats.iter().collect::<Vec<_>>(), EPOCH_LENGTH);
    for seat in &seats[..3] {
        seat.init(&founding);
    }
    let live: Vec<Live> = seats[..3].iter().map(Seat::start).collect();
    let alice = ed25519::PrivateKey::from_seed(11);
    let runtime = client_runtime();
    let (kept, released) = (part(b"kept"), part(b"released"));

    runtime.block_on(async {
        let mut changes = live[0].client.changes("probe").await.unwrap();
        let steps = vec![put_part(b"kept"), put_part(b"released"), set(b"put", b"1")];
        let put = frame(&live[0].client, &alice, steps).await;
        live[0].client.submit(put, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"put"]).await;
    });

    seats[3].join(&live[0].client);
    let (read, served) = oneshot::channel();
    let (open, gate) = oneshot::channel();
    let gated = Arc::new(Gated {
        source: live[0].client.clone(),
        read: StdMutex::new(Some(read)),
        gate: futures::lock::Mutex::new(Some(gate)),
    });
    let proxy = runtime.block_on(async {
        let listener = ::tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = axum::Router::new()
            .route(noded::wire::route::BLOBS, axum::routing::post(gated_blobs))
            .with_state(gated);
        ::tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        base
    });
    seats[3].workspace.write_source(&proxy).unwrap();
    let (joined, store) = seats[3].start_handing(LoadConfig::default(), |running| {
        running.daemon.blobs.store().clone()
    });

    runtime.block_on(async {
        served.await.unwrap();
        let mut sent = live[1].client.changes("probe").await.unwrap();
        let mut changes = joined.client.changes("probe").await.unwrap();
        let steps = vec![
            Step::Op(HostOp::BlobRelease(released)),
            set(b"released", b"1"),
        ];
        let release = frame(&live[1].client, &alice, steps).await;
        live[1]
            .client
            .submit(release, Preconfirm::Off)
            .await
            .unwrap();
        landed(&mut sent, &[b"released"]).await;
        open.send(()).unwrap();
        landed(&mut changes, &[b"released"]).await;
        let mut blocks = joined.client.changes(host::RECENT).await.unwrap();
        while !filled(&joined.client).await {
            blocks.next().await.unwrap().unwrap();
        }
        assert!(joined.client.missing_blobs().await.unwrap().is_empty());
        assert!(joined.client.blob(kept).await.unwrap().is_some());
        assert_eq!(joined.client.blob(released).await.unwrap(), None);
    });
    assert!(store.has(&kept), "the filled part is in the blob store");
    assert!(
        !store.has(&released),
        "a part released while it was on its way leaves nothing in the blob store"
    );

    runtime.block_on(async {
        for (seat, node) in seats
            .iter()
            .zip(live.iter().chain(std::iter::once(&joined)))
        {
            seat.admin(&node.client, Admin::Shutdown).await;
        }
    });
    for node in live.into_iter().chain(std::iter::once(joined)) {
        node.thread.join().unwrap();
    }
}

#[test]
fn a_read_of_a_blob_no_member_gives_is_answered_and_a_stream_goes_on_past_it() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let founding = founding(root.path(), &[&seat], EPOCH_LENGTH);
    seat.init(&founding);
    let (live, daemon) =
        seat.start_handing(LoadConfig::default(), |running| running.daemon.clone());
    let client = live.client.clone();
    let runtime = client_runtime();
    let alice = ed25519::PrivateKey::from_seed(11);
    let (lost, kept) = (part(b"lost"), part(b"kept"));

    runtime.block_on(async {
        reach(&client, 1).await;
        let mut changes = client.changes("probe").await.unwrap();
        let steps = vec![put_part(b"lost"), put_part(b"kept"), set(b"put", b"1")];
        let put = frame(&client, &alice, steps).await;
        client.submit(put, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"put"]).await;
        daemon.blobs.store().remove(&lost).unwrap();
        let read = client.blob(lost).await;
        assert!(
            matches!(&read, Err(node_client::Error::Refused(refusal)) if refusal.reason == reason::NOT_FOUND),
            "{read:?}"
        );
        let streamed = client.blobs(&[lost, kept]).await.unwrap();
        assert_eq!(streamed.len(), 2);
        assert_eq!(streamed[0], None, "a blob no member gives is answered as not served");
        assert!(streamed[1].is_some(), "the stream goes on past it");
    });
    drop(daemon);

    runtime.block_on(seat.admin(&client, Admin::Shutdown));
    live.thread.join().unwrap();
}

struct Sourced {
    source: Client,
    asked: StdMutex<Vec<Vec<BlobId>>>,
}

async fn sourced_blobs(
    axum::extract::State(sourced): axum::extract::State<Arc<Sourced>>,
    body: axum::body::Bytes,
) -> Vec<u8> {
    let ids: Vec<BlobId> = abi::decode(&body).unwrap();
    sourced.asked.lock().unwrap().push(ids.clone());
    abi::encode(&sourced.source.blobs(&ids).await.unwrap())
}

#[test]
fn a_block_whose_blob_no_member_gives_over_halo_applies_with_the_blob_from_the_join_source() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let validator = Seat::unreachable(root.path(), "n0");
    let mut resident = Seat::unreachable(root.path(), "n1");
    resident.address = None;
    let founding = founding(root.path(), &[&validator], EPOCH_LENGTH);
    validator.init(&founding);
    let live = validator.start();
    let client = live.client.clone();
    let alice = ed25519::PrivateKey::from_seed(11);
    let runtime = client_runtime();

    resident.join(&client);
    let sourced = Arc::new(Sourced {
        source: client.clone(),
        asked: StdMutex::new(Vec::new()),
    });
    let proxy = runtime.block_on(async {
        let listener = ::tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = axum::Router::new()
            .route(
                noded::wire::route::BLOBS,
                axum::routing::post(sourced_blobs),
            )
            .with_state(sourced.clone());
        ::tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        base
    });
    resident.workspace.write_source(&proxy).unwrap();
    let (follower, store) = resident.start_handing(LoadConfig::default(), |running| {
        running.daemon.blobs.store().clone()
    });
    let page = root.path().join("page");
    std::fs::write(&page, b"only the source gives it").unwrap();

    runtime.block_on(async {
        let (id, bundle) = put_page(&client, &page, 1).await;
        let status = client.status().await.unwrap();
        let role = status.roles.get(role::BLOBS).unwrap().clone();
        client
            .held(&role, bundle, &ed25519::PrivateKey::from_seed(PUTTER_SEED))
            .await
            .unwrap();
        let mut changes = follower.client.changes("probe").await.unwrap();
        let steps = vec![Step::Op(HostOp::BlobGet(id)), set(b"read", b"1")];
        let read = frame(&client, &alice, steps).await;
        client.submit(read, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"read"]).await;
        assert!(
            store.has(&id),
            "the resident applied the block that reads the blob and holds its file"
        );
        let later = frame(&client, &alice, vec![set(b"later", b"1")]).await;
        client.submit(later, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"later"]).await;
        let named = format!("{id:?}");
        let lines: Vec<String> = follower
            .client
            .logs()
            .await
            .unwrap()
            .into_iter()
            .filter(|line| line.contains("blob_from_source") && line.contains(&named))
            .collect();
        assert!(
            lines.is_empty(),
            "the put's landing streamed the blob from the source, so no read waited on halo: {lines:?}"
        );
        let asked = sourced.asked.lock().unwrap().clone();
        assert!(asked.contains(&vec![id]), "{asked:?}");
        validator.admin(&client, Admin::Shutdown).await;
        resident.admin(&follower.client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
    follower.thread.join().unwrap();
}

#[test]
fn a_blob_a_block_puts_again_after_the_fill_found_it_unnamed_keeps_its_file() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let founding = founding(root.path(), &[&seat], EPOCH_LENGTH);
    seat.init(&founding);
    let (live, daemon) =
        seat.start_handing(LoadConfig::default(), |running| running.daemon.clone());
    let client = live.client.clone();
    let runtime = client_runtime();
    let alice = ed25519::PrivateKey::from_seed(11);
    let (again, gone) = (part(b"again"), part(b"gone"));

    runtime.block_on(async {
        reach(&client, 1).await;
        for body in [&b"again"[..], &b"gone"[..]] {
            let framed = blob::frame("part", body).unwrap();
            let kept = daemon.blobs.keep(part(body), framed).await;
            assert_eq!(kept, Ok(blob::service::Kept::Landed));
        }
        assert_eq!(client.blob(again).await.unwrap(), None);
        assert_eq!(client.blob(gone).await.unwrap(), None);
        let mut changes = client.changes("probe").await.unwrap();
        let put = frame(&client, &alice, vec![put_part(b"again"), set(b"put", b"1")]).await;
        client.submit(put, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"put"]).await;
        let rechecked = daemon
            .drop_unnamed(BTreeSet::from([again, gone]))
            .await
            .unwrap();
        assert!(
            rechecked,
            "the view the re-check read is the newest block's"
        );
        assert!(
            daemon.blobs.store().has(&again),
            "a blob a block put again after it was found unnamed keeps its file"
        );
        assert!(
            !daemon.blobs.store().has(&gone),
            "a blob still unnamed leaves no file"
        );
        assert!(client.blob(again).await.unwrap().is_some());
        assert_eq!(client.blob(gone).await.unwrap(), None);
    });
    drop(daemon);

    runtime.block_on(seat.admin(&client, Admin::Shutdown));
    live.thread.join().unwrap();
}

#[test]
fn a_blob_found_unnamed_keeps_its_file_while_the_newest_view_lags_the_tip() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let founding = founding(root.path(), &[&seat], EPOCH_LENGTH);
    seat.init(&founding);
    let (live, daemon) =
        seat.start_handing(LoadConfig::default(), |running| running.daemon.clone());
    let client = live.client.clone();
    let runtime = client_runtime();
    let gone = part(b"gone");

    runtime.block_on(async {
        reach(&client, 1).await;
        let framed = blob::frame("part", b"gone").unwrap();
        let kept = daemon.blobs.keep(gone, framed).await;
        assert_eq!(kept, Ok(blob::service::Kept::Landed));
        let held = daemon.hold().await.unwrap();
        let viewed = daemon.view().unwrap().tip().height;
        let ids = BTreeSet::from([gone]);
        let (behind, caught_up) = ::tokio::task::spawn_blocking({
            let daemon = daemon.clone();
            move || {
                daemon.tips.send_replace(viewed + 1);
                let behind = daemon.unnamed_dropped(&held, &ids).unwrap();
                let kept = daemon.blobs.store().has(&gone);
                daemon.tips.send_replace(viewed);
                let caught_up = daemon.unnamed_dropped(&held, &ids).unwrap();
                held.release();
                ((behind, kept), caught_up)
            }
        })
        .await
        .unwrap();
        assert_eq!(
            behind,
            (false, true),
            "a blob stays on disk while the newest view lags the tip"
        );
        assert!(caught_up, "the re-check runs once the view is the tip's");
    });
    assert!(
        !daemon.blobs.store().has(&gone),
        "a blob still unnamed leaves no file"
    );
    drop(daemon);

    runtime.block_on(seat.admin(&client, Admin::Shutdown));
    live.thread.join().unwrap();
}

#[test]
fn blocks_finalize_while_dropping_unnamed_blobs_waits_for_an_rpc_blocking_thread() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let founding = founding(root.path(), &[&seat], EPOCH_LENGTH);
    seat.init(&founding);
    let load = LoadConfig {
        rpc_blocking_threads: Some(RPC_BLOCKING_THREADS),
        ..LoadConfig::default()
    };
    let (live, (daemon, rpc)) =
        seat.start_handing(load, |running| (running.daemon.clone(), running.rpc()));
    let rpc = rpc.expect("a running node serves rpc");
    let client = live.client.clone();
    let runtime = client_runtime();
    let gone = part(b"gone");
    runtime.block_on(async {
        reach(&client, 1).await;
        let framed = blob::frame("part", b"gone").unwrap();
        let kept = daemon.blobs.keep(gone, framed).await;
        assert_eq!(kept, Ok(blob::service::Kept::Landed));
    });
    let (mut blocks, from) = runtime.block_on(async {
        let blocks = client.changes(host::RECENT).await.unwrap();
        (blocks, client.status().await.unwrap().height)
    });
    let release = Arc::new(std::sync::RwLock::new(()));
    let held = release.write().unwrap();
    let (holding, holds) = mpsc::channel();
    for _ in 0..RPC_BLOCKING_THREADS.get() {
        let release = release.clone();
        let holding = holding.clone();
        rpc.spawn_blocking(move || {
            holding.send(()).unwrap();
            drop(release.read().unwrap());
        });
    }
    for _ in 0..RPC_BLOCKING_THREADS.get() {
        holds.recv().unwrap();
    }
    let (asking, asked) = mpsc::channel();
    let dropping = {
        let daemon = daemon.clone();
        rpc.spawn(async move {
            asking.send(()).unwrap();
            daemon.drop_unnamed(BTreeSet::from([gone])).await
        })
    };
    asked.recv().unwrap();
    runtime.block_on(async {
        let mut height = from;
        while height < from + EPOCH_LENGTH {
            height = blocks.next().await.unwrap().unwrap().height;
        }
    });
    drop(held);
    let rechecked = runtime.block_on(dropping).unwrap().unwrap();
    assert!(rechecked);
    assert!(
        !daemon.blobs.store().has(&gone),
        "a blob still unnamed leaves no file"
    );
    drop(daemon);

    runtime.block_on(seat.admin(&client, Admin::Shutdown));
    live.thread.join().unwrap();
}

fn staged(staging: &Path) -> Vec<String> {
    let listed = std::fs::read_dir(staging);
    let entries = match listed {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("the staging folder reads: {error}"),
    };
    entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

async fn landed_page(client: &Client, path: &Path, salt: u64) -> u64 {
    let status = client.status().await.unwrap();
    let entry = blob::file_entry("page", path).unwrap();
    let upload = Upload {
        kind: "page".into(),
        path: path.to_path_buf(),
    };
    let put = put_frame(&status, vec![entry], salt);
    let (height, receipt) = client.land_blobs(&put, vec![upload]).await.unwrap();
    assert!(
        matches!(receipt.outcome, Outcome::Applied { .. }),
        "the put applies: {receipt:?}"
    );
    height
}

const PROXY_BODY_CAP: usize = 100_000_000;

struct CappedProxy {
    node: String,
    http: reqwest::Client,
    largest_body: AtomicUsize,
    lose_one_answer: std::sync::atomic::AtomicBool,
    lose_whole_answer: std::sync::atomic::AtomicBool,
}

async fn capped_forward(
    axum::extract::State(proxy): axum::extract::State<Arc<CappedProxy>>,
    uri: axum::http::Uri,
    body: axum::body::Body,
) -> (axum::http::StatusCode, Vec<u8>) {
    let Ok(body) = axum::body::to_bytes(body, PROXY_BODY_CAP).await else {
        let refused = axum::http::StatusCode::PAYLOAD_TOO_LARGE;
        return (refused, b"the body is over the proxy's cap".to_vec());
    };
    proxy.largest_body.fetch_max(body.len(), Ordering::Relaxed);
    let answer = proxy
        .http
        .post(format!("{}{}", proxy.node, uri.path()))
        .body(body)
        .send()
        .await
        .unwrap();
    let status = axum::http::StatusCode::from_u16(answer.status().as_u16()).unwrap();
    let answered = answer.bytes().await.unwrap().to_vec();
    let a_part = uri.path() == noded::wire::route::BLOB_PUT_PART;
    let whole = matches!(
        abi::decode::<noded::wire::PartPut>(&answered),
        Ok(noded::wire::PartPut::Submitted(_))
    );
    let lost_first = a_part && proxy.lose_one_answer.swap(false, Ordering::Relaxed);
    let lost_whole = whole && proxy.lose_whole_answer.swap(false, Ordering::Relaxed);
    let lost = lost_first || lost_whole;
    if lost {
        let gateway = axum::http::StatusCode::BAD_GATEWAY;
        return (gateway, b"the node's answer was lost".to_vec());
    }
    (status, answered)
}

async fn capped_proxy(node: &Client) -> (Arc<CappedProxy>, Client) {
    let proxy = Arc::new(CappedProxy {
        node: node.base().to_string(),
        http: reqwest::Client::new(),
        largest_body: AtomicUsize::new(0),
        lose_one_answer: std::sync::atomic::AtomicBool::new(true),
        lose_whole_answer: std::sync::atomic::AtomicBool::new(true),
    });
    let listener = ::tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .fallback(capped_forward)
        .with_state(proxy.clone());
    ::tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (proxy, Client::from(base))
}

fn write_noise(path: &Path, len: usize, seed: u64) {
    let mut state = seed;
    let mut noise = Vec::with_capacity(len + 8);
    while noise.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        noise.extend_from_slice(&state.to_le_bytes());
    }
    noise.truncate(len);
    std::fs::write(path, noise).unwrap();
}

#[test]
fn a_put_bigger_than_a_proxy_body_cap_lands_through_that_proxy() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let founding = founding(root.path(), &[&seat], EPOCH_LENGTH);
    seat.init(&founding);
    let live = seat.start();
    let client = live.client.clone();
    let staging = seat.workspace.dir().join(host::BLOBS_DIR).join(".staging");
    let wide = root.path().join("wide");
    let narrow = root.path().join("narrow");
    write_noise(&wide, 100 << 20, 1);
    write_noise(&narrow, 40 << 20, 2);

    client_runtime().block_on(async {
        reach(&client, 1).await;
        let (proxy, through) = capped_proxy(&client).await;
        let paths = [&wide, &narrow];
        let entries: Vec<Entry> = paths
            .iter()
            .map(|path| blob::file_entry("output", path).unwrap())
            .collect();
        let uploads: Vec<Upload> = paths
            .iter()
            .map(|path| Upload {
                kind: "output".into(),
                path: path.to_path_buf(),
            })
            .collect();
        let status = client.status().await.unwrap();
        let put = put_frame(&status, entries.clone(), 1);
        let blocks = client.changes(host::RECENT).await.unwrap();
        through.put_blobs(&put, uploads).await.unwrap();
        let (height, receipt) = client.landed(&put, blocks).await.unwrap();
        let Outcome::Applied { output } = receipt.outcome else {
            panic!("the put applies: {receipt:?}");
        };
        let bundle: u64 = abi::decode(&output).unwrap();
        let blobs_role = status.roles.get(role::BLOBS).unwrap();
        let putter = ed25519::PrivateKey::from_seed(PUTTER_SEED);
        client.held(blobs_role, bundle, &putter).await.unwrap();
        let read = client.blob(entries[1].id).await.unwrap().unwrap();
        assert_eq!(
            blob::id_of(HashKind::Sha256, &read).unwrap(),
            entries[1].id,
            "the blob cut across two slices reads back whole"
        );
        let largest = proxy.largest_body.load(Ordering::Relaxed);
        assert!(
            largest <= PROXY_BODY_CAP,
            "no request through the proxy is over its cap: {largest}"
        );
        assert!(
            !proxy.lose_one_answer.load(Ordering::Relaxed),
            "one slice's answer was lost, and the put resumed from what the node held"
        );
        assert!(
            !proxy.lose_whole_answer.load(Ordering::Relaxed),
            "the answer to the slice that made the put whole was lost, and the put still went on"
        );
        reach(&client, height + 1).await;
        let left = staged(&staging);
        assert!(
            left.is_empty(),
            "a landed put leaves nothing staged: {left:?}"
        );
        seat.admin(&client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
}

#[test]
fn an_upload_leaves_nothing_staged_once_its_put_lands_names_a_held_blob_or_is_refused() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let founding = founding(root.path(), &[&seat], EPOCH_LENGTH);
    seat.init(&founding);
    let live = seat.start();
    let client = live.client.clone();
    let staging = seat.workspace.dir().join(host::BLOBS_DIR).join(".staging");
    let page = root.path().join("page");
    std::fs::write(&page, b"put twice").unwrap();

    client_runtime().block_on(async {
        reach(&client, 1).await;
        let first = landed_page(&client, &page, 1).await;
        reach(&client, first + 1).await;
        let left = staged(&staging);
        assert!(
            left.is_empty(),
            "a put that landed leaves nothing staged: {left:?}"
        );
        let again = landed_page(&client, &page, 2).await;
        reach(&client, again + 1).await;
        let left = staged(&staging);
        assert!(
            left.is_empty(),
            "a put of a blob the node holds leaves nothing staged: {left:?}"
        );

        let framed = blob::frame("page", b"refused").unwrap();
        let entry = Entry::of(&framed).unwrap();
        let status = client.status().await.unwrap();
        let stale = Tip {
            height: 0,
            id: [7; 32],
        };
        let put = Frame::sign(
            &ed25519::PrivateKey::from_seed(PUTTER_SEED),
            NETWORK.as_bytes(),
            stale,
            Some(3),
            status.roles.get(role::BLOBS).unwrap(),
            abi::encode(&blob::contract::Op::Put { blobs: vec![entry] }),
        );
        let refused = client.put_framed(&put, vec![framed]).await;
        let Err(node_client::Error::Refused(_)) = refused else {
            panic!("a put anchored to no recent block is refused");
        };
        let left = staged(&staging);
        assert!(
            left.is_empty(),
            "a refused put leaves nothing staged: {left:?}"
        );

        let framed = blob::frame("page", b"anchored above the tip").unwrap();
        let entry = Entry::of(&framed).unwrap();
        let status = client.status().await.unwrap();
        let above = Tip {
            height: status.height + host::ANCHOR_WINDOW,
            id: [7; 32],
        };
        let put = Frame::sign(
            &ed25519::PrivateKey::from_seed(PUTTER_SEED),
            NETWORK.as_bytes(),
            above,
            Some(4),
            status.roles.get(role::BLOBS).unwrap(),
            abi::encode(&blob::contract::Op::Put { blobs: vec![entry] }),
        );
        let unread = client.put_framed(&put, Vec::new()).await;
        let Err(node_client::Error::Refused(refusal)) = unread else {
            panic!("a put anchored above the tip is refused");
        };
        assert_eq!(
            refusal.reason,
            reason::ANCHOR,
            "a put anchored above the tip is refused before its body is read"
        );
        let left = staged(&staging);
        assert!(
            left.is_empty(),
            "a put anchored above the tip claims nothing: {left:?}"
        );
        seat.admin(&client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
}

#[test]
fn blobs_held_answers_each_id_as_a_read_would_and_a_released_one_is_not_held() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let founding = founding(root.path(), &[&seat], EPOCH_LENGTH);
    seat.init(&founding);
    let live = seat.start();
    let alice = ed25519::PrivateKey::from_seed(11);
    let (kept, released, never) = (part(b"kept"), part(b"released"), part(b"never put"));
    client_runtime().block_on(async {
        let client = &live.client;
        let mut changes = client.changes("probe").await.unwrap();
        let steps = vec![put_part(b"kept"), put_part(b"released"), set(b"put", b"1")];
        let put = frame(client, &alice, steps).await;
        client.submit(put, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"put"]).await;
        assert_eq!(
            client.blobs_held(&[kept, released, never]).await.unwrap(),
            [true, true, false]
        );
        let steps = vec![
            Step::Op(HostOp::BlobRelease(released)),
            set(b"released", b"1"),
        ];
        let release = frame(client, &alice, steps).await;
        client.submit(release, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"released"]).await;
        assert_eq!(
            client
                .blobs_held(&[kept, released, never, kept])
                .await
                .unwrap(),
            [true, false, false, true]
        );
        assert_eq!(client.blob(released).await.unwrap(), None);
        assert!(client.blobs_held(&[]).await.unwrap().is_empty());
        seat.admin(client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
}

#[test]
fn a_follower_whose_block_reads_a_blob_no_member_holds_readopts_the_state_at_the_head() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let validator = Seat::new(root.path(), "n0");
    let mut resident = Seat::new(root.path(), "n1");
    resident.address = None;
    let founding = founding(root.path(), &[&validator], EPOCH_LENGTH);
    validator.init(&founding);
    let rpc = an_rpc_cpu();
    let live = validator.start_with(rpc_on(&rpc));
    if let Some(cpus) = &rpc {
        assert_eq!(
            tidy_threads_cpus(),
            vec![cpus.clone()],
            "a started node's blob tidy runs on its rpc cpus"
        );
    }
    let client = live.client.clone();
    let alice = ed25519::PrivateKey::from_seed(11);
    let runtime = client_runtime();
    let lost = part(b"lost");

    runtime.block_on(put_lost(&client, &alice));
    resident.join(&client);
    let read = runtime.block_on(read_then_released(&client, &alice, lost));

    let follower = resident.start_with(rpc_on(&rpc));
    runtime.block_on(async {
        let named = format!("{lost:?}");
        let tip = client.status().await.unwrap().height;
        let mut blocks = client.changes(host::RECENT).await.unwrap();
        let mut readopted = BTreeSet::new();
        loop {
            let caught_up = follower.client.status().await.unwrap().height >= tip;
            let lines = follower.client.logs().await.unwrap();
            let asked_again: Vec<&String> = lines
                .iter()
                .filter(|line| line.contains("blob_unfetched") && line.contains(&named))
                .collect();
            assert!(
                asked_again.is_empty(),
                "the follower asks again for a part no member holds: {asked_again:?}"
            );
            readopted.extend(
                lines
                    .into_iter()
                    .filter(|line| line.contains("state_readopted") && line.contains(&named)),
            );
            if caught_up {
                break;
            }
            blocks.next().await.unwrap().unwrap();
        }
        let readopted: Vec<String> = readopted.into_iter().collect();
        assert_eq!(readopted.len(), 1, "{readopted:?}");
        assert!(
            readopted[0].contains(&format!("block={read}")),
            "the line names the block that reads the part: {readopted:?}"
        );
        let after = frame(&client, &alice, vec![set(b"after", b"1")]).await;
        client.submit(after, Preconfirm::Off).await.unwrap();
        let mut blocks = client.changes(host::RECENT).await.unwrap();
        while follower
            .client
            .state_value("probe", b"after")
            .await
            .unwrap()
            .is_none()
        {
            blocks.next().await.unwrap().unwrap();
        }
        if let Some(cpus) = &rpc {
            assert_eq!(
                tidy_threads_cpus(),
                vec![cpus.clone(); 2],
                "the blob tidy of a node that re-adopted its state runs on its rpc cpus"
            );
        }
        resident.admin(&follower.client, Admin::Shutdown).await;
    });
    follower.thread.join().unwrap();

    let follower = resident.start();
    runtime.block_on(async {
        let mut changes = client.changes("probe").await.unwrap();
        let again = frame(&client, &alice, vec![set(b"again", b"1")]).await;
        client.submit(again, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"again"]).await;
        let mut blocks = client.changes(host::RECENT).await.unwrap();
        while follower
            .client
            .state_value("probe", b"again")
            .await
            .unwrap()
            .is_none()
        {
            blocks.next().await.unwrap().unwrap();
        }
        validator.admin(&client, Admin::Shutdown).await;
        resident.admin(&follower.client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
    follower.thread.join().unwrap();
}

fn cycle_part(n: u8) -> Vec<u8> {
    [b"cycle-".as_slice(), &[n]].concat()
}

const CYCLES: u8 = 6;

async fn put_cycles(client: &Client, alice: &ed25519::PrivateKey) -> Vec<BlobId> {
    reach(client, 1).await;
    let mut changes = client.changes("probe").await.unwrap();
    let mut put = Vec::new();
    for n in 0..CYCLES {
        let key = [b'p', n];
        let steps = vec![put_part(&cycle_part(n)), set(&key, b"1")];
        client
            .submit(frame(client, alice, steps).await, Preconfirm::Off)
            .await
            .unwrap();
        landed(&mut changes, &[&key]).await;
        put.push(part(&cycle_part(n)));
    }
    put
}

async fn read_and_release_cycles(client: &Client, alice: &ed25519::PrivateKey, parts: &[BlobId]) {
    let mut changes = client.changes("probe").await.unwrap();
    for (n, id) in (0u8..).zip(parts) {
        let (read, gone) = ([b'r', n], [b'g', n]);
        let steps = vec![Step::Op(HostOp::BlobGet(*id)), set(&read, b"1")];
        client
            .submit(frame(client, alice, steps).await, Preconfirm::Off)
            .await
            .unwrap();
        landed(&mut changes, &[&read]).await;
        let steps = vec![Step::Op(HostOp::BlobRelease(*id)), set(&gone, b"1")];
        client
            .submit(frame(client, alice, steps).await, Preconfirm::Off)
            .await
            .unwrap();
        landed(&mut changes, &[&gone]).await;
    }
    let later = frame(client, alice, vec![set(b"later", b"1")]).await;
    client.submit(later, Preconfirm::Off).await.unwrap();
    landed(&mut changes, &[b"later"]).await;
}

#[test]
fn a_follower_its_source_holds_released_blobs_for_replays_reads_of_parts_put_before_its_head_to_the_tip_and_the_source_lets_them_go_after()
 {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let validator = Seat::unreachable(root.path(), "n0");
    let mut resident = Seat::unreachable(root.path(), "n1");
    resident.address = None;
    let founding = founding(root.path(), &[&validator], EPOCH_LENGTH);
    validator.init(&founding);
    let live = validator.start();
    let client = live.client.clone();
    let alice = ed25519::PrivateKey::from_seed(11);
    let runtime = client_runtime();

    let parts = runtime.block_on(put_cycles(&client, &alice));
    resident.join(&client);
    let held = runtime.block_on(async {
        let head = client.status().await.unwrap().height;
        let signed = |key: &ed25519::PrivateKey, anchor: Tip| {
            Frame::sign_hold(key, NETWORK.as_bytes(), anchor, abi::encode(&head))
        };
        let mut blocks = client.changes(host::RECENT).await.unwrap();
        let held = loop {
            let anchor = client.status().await.unwrap().anchor();
            match client.hold_blobs(&signed(&resident.identity, anchor)).await {
                Ok(held) => break held,
                Err(node_client::Error::Refused(refusal))
                    if refusal.reason == reason::UNAUTHORIZED =>
                {
                    blocks.next().await.unwrap().unwrap();
                }
                Err(error) => panic!("a member's hold is refused: {error}"),
            }
        };
        let anchor = client.status().await.unwrap().anchor();
        let stranger = client.hold_blobs(&signed(&alice, anchor)).await;
        let Err(node_client::Error::Refused(refusal)) = stranger else {
            panic!("a hold signed by a key that is no member is refused");
        };
        assert_eq!(refusal.reason, reason::UNAUTHORIZED);
        let stale = Tip {
            height: 0,
            id: [7; 32],
        };
        let replayed = client.hold_blobs(&signed(&resident.identity, stale)).await;
        assert!(
            matches!(replayed, Err(node_client::Error::Refused(_))),
            "a member's hold anchored to no recent block is refused"
        );
        read_and_release_cycles(&client, &alice, &parts).await;
        held
    });

    let follower = resident.start();
    runtime.block_on(async {
        let tip = client.status().await.unwrap().height;
        let mut blocks = client.changes(host::RECENT).await.unwrap();
        while follower.client.status().await.unwrap().height < tip {
            blocks.next().await.unwrap().unwrap();
        }
        let lines = follower.client.logs().await.unwrap();
        let readopted: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains("state_readopted"))
            .collect();
        assert!(
            readopted.is_empty(),
            "a follower its source holds released blobs for replays every block: {readopted:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("blobs_retained")),
            "the follower holds the blobs released past its own tip at its source"
        );
        let mut changes = follower.client.changes("probe").await.unwrap();
        let after = frame(&client, &alice, vec![set(b"after", b"1")]).await;
        client.submit(after, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"after"]).await;
        resident.admin(&follower.client, Admin::Shutdown).await;

        drop(held);
        let mut changes = client.changes("probe").await.unwrap();
        let gone = frame(&client, &alice, vec![set(b"gone", b"1")]).await;
        client.submit(gone, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"gone"]).await;
        let mut blocks = client.changes(host::RECENT).await.unwrap();
        while client
            .blobs(&parts)
            .await
            .unwrap()
            .iter()
            .any(Option::is_some)
        {
            blocks.next().await.unwrap().unwrap();
        }
        validator.admin(&client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
    follower.thread.join().unwrap();
}

#[test]
fn a_follower_no_member_answers_over_halo_readopts_once_its_source_no_longer_serves_the_blob() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let validator = Seat::unreachable(root.path(), "n0");
    let mut resident = Seat::unreachable(root.path(), "n1");
    resident.address = None;
    let founding = founding(root.path(), &[&validator], EPOCH_LENGTH);
    validator.init(&founding);
    let live = validator.start();
    let client = live.client.clone();
    let alice = ed25519::PrivateKey::from_seed(11);
    let runtime = client_runtime();
    let lost = part(b"lost");

    runtime.block_on(put_lost(&client, &alice));
    resident.join(&client);
    let read = runtime.block_on(read_then_released(&client, &alice, lost));

    let follower = resident.start();
    runtime.block_on(async {
        let named = format!("{lost:?}");
        let tip = client.status().await.unwrap().height;
        let mut blocks = client.changes(host::RECENT).await.unwrap();
        while follower.client.status().await.unwrap().height < tip {
            blocks.next().await.unwrap().unwrap();
        }
        let readopted: Vec<String> = follower
            .client
            .logs()
            .await
            .unwrap()
            .into_iter()
            .filter(|line| line.contains("state_readopted") && line.contains(&named))
            .collect();
        assert_eq!(readopted.len(), 1, "{readopted:?}");
        assert!(
            readopted[0].contains(&format!("block={read}")),
            "the line names the block that reads the part: {readopted:?}"
        );
        validator.admin(&client, Admin::Shutdown).await;
        resident.admin(&follower.client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
    follower.thread.join().unwrap();
}

#[test]
fn a_readopting_follower_names_the_head_it_readopted_only_once_it_serves_that_heads_lanes_and_seats()
 {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let validator = Seat::new(root.path(), "n0");
    let mut resident = Seat::new(root.path(), "n1");
    resident.address = None;
    let founding = founding(root.path(), &[&validator], EPOCH_LENGTH);
    validator.init(&founding);
    let live = validator.start();
    let client = live.client.clone();
    let alice = ed25519::PrivateKey::from_seed(11);
    let runtime = client_runtime();
    let lost = part(b"lost");

    runtime.block_on(put_lost(&client, &alice));
    resident.join(&client);
    let read = runtime.block_on(read_then_released(&client, &alice, lost));
    let tip = runtime.block_on(async { client.status().await.unwrap().height });

    let (follower, (daemon, retabling, reseating)) =
        resident.start_handing(LoadConfig::default(), |running| {
            (
                running.daemon.clone(),
                running.daemon.retabling.arm(),
                running.daemon.reseating.arm(),
            )
        });
    runtime.block_on(async {
        let (_past_the_read, until) = ::tokio::sync::watch::channel(read + 1);
        let (retabled, readopted) = futures::join!(
            served_before_announced(&follower.client, retabling, read, until.clone()),
            served_before_announced(&follower.client, reseating, read, until),
        );
        assert_eq!(
            retabled, readopted,
            "the follower retables and reseats at the head it readopted"
        );
        assert!(
            readopted >= tip,
            "the follower served block {readopted}, short of the source's head {tip} it readopts"
        );
        daemon
            .tips
            .subscribe()
            .wait_for(|height| *height >= readopted)
            .await
            .unwrap();
        resident.admin(&follower.client, Admin::Shutdown).await;
        validator.admin(&client, Admin::Shutdown).await;
    });
    drop(daemon);
    follower.thread.join().unwrap();
    live.thread.join().unwrap();
}

#[test]
fn a_follower_whose_state_lost_its_height_joins_again_from_its_source_when_it_starts() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let validator = Seat::new(root.path(), "n0");
    let mut resident = Seat::new(root.path(), "n1");
    resident.address = None;
    let founding = founding(root.path(), &[&validator], EPOCH_LENGTH);
    validator.init(&founding);
    let live = validator.start();
    let client = live.client.clone();
    let alice = ed25519::PrivateKey::from_seed(11);
    let runtime = client_runtime();

    resident.join(&client);
    let follower = resident.start();
    runtime.block_on(async {
        let height = client.status().await.unwrap().height;
        reach(&follower.client, height).await;
        resident.admin(&follower.client, Admin::Shutdown).await;
    });
    follower.thread.join().unwrap();
    let storage = state::Storage::open(&resident.workspace.dir().join(host::STATE_DIR)).unwrap();
    storage.unmark().unwrap();
    storage.flush().unwrap();
    drop(storage);

    let follower = resident.start();
    runtime.block_on(async {
        let mut changes = client.changes("probe").await.unwrap();
        let after = frame(&client, &alice, vec![set(b"after", b"1")]).await;
        client.submit(after, Preconfirm::Off).await.unwrap();
        landed(&mut changes, &[b"after"]).await;
        let mut blocks = client.changes(host::RECENT).await.unwrap();
        while follower
            .client
            .state_value("probe", b"after")
            .await
            .unwrap()
            .is_none()
        {
            blocks.next().await.unwrap().unwrap();
        }
        validator.admin(&client, Admin::Shutdown).await;
        resident.admin(&follower.client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
    follower.thread.join().unwrap();
}
