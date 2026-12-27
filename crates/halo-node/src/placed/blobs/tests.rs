use std::os::unix::fs::PermissionsExt as _;

use abi::HashKind;

use super::*;

const FIRST_HEAD: u64 = 9;

fn framed(body: &[u8]) -> (BlobId, Vec<u8>) {
    let framed = blob::frame("part", body).unwrap();
    let id = blob::id_of(HashKind::Sha256, &framed).unwrap();
    (id, framed)
}

fn id(body: &[u8]) -> BlobId {
    framed(body).0
}

fn part(body: &[u8]) -> Option<Blob> {
    Some(Blob {
        kind: "part".to_owned(),
        body: body.to_vec(),
    })
}

struct Node {
    held: BTreeMap<BlobId, Vec<u8>>,
    asked: Mutex<Vec<BlobId>>,
}

impl Node {
    fn holding(bodies: &[&[u8]]) -> Node {
        Node {
            held: bodies.iter().map(|body| framed(body)).collect(),
            asked: Mutex::default(),
        }
    }

    async fn served(&self, ids: Vec<BlobId>) -> node_client::Result<Vec<Served>> {
        let served = ids.iter().map(|id| match self.held.get(id) {
            Some(framed) => Served::Held(framed.clone()),
            None => Served::Absent,
        });
        let served = served.collect();
        self.asked.lock().unwrap().extend(ids);
        Ok(served)
    }

    fn asked(&self) -> Vec<BlobId> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

fn plenty(_: &Path) -> io::Result<u64> {
    Ok(1 << 30)
}

fn unknown(_: &Path) -> io::Result<u64> {
    Err(io::ErrorKind::PermissionDenied.into())
}

async fn begun(home: &Path, room: Room) -> Blobs {
    let blobs = Blobs::kept_in(home, room);
    blobs.begin(FIRST_HEAD).await;
    blobs
}

async fn read(blobs: &Blobs, node: &Node, ids: &[BlobId]) -> Vec<Option<Blob>> {
    let reading = blobs.read_or_asked(ids, |lacked| node.served(lacked));
    let (read, came) = reading.await.unwrap();
    blobs.keep(came).await.unwrap();
    read
}

async fn headed(blobs: &Blobs, height: u64) {
    blobs
        .on_disk(move |kept| kept.tend(height))
        .await
        .unwrap()
        .expect("the halo keeps blobs from its first head on");
}

fn files(home: &Path) -> usize {
    fs::read_dir(home.join(FOLDER)).unwrap().count()
}

#[tokio::test]
async fn a_conversation_read_again_asks_the_node_only_for_what_was_added() {
    let home = tempfile::tempdir().unwrap();
    let blobs = begun(home.path(), plenty).await;
    let node = Node::holding(&[b"one", b"two", b"three"]);
    let [one, two, three] = [id(b"one"), id(b"two"), id(b"three")];

    let first = read(&blobs, &node, &[one, two]).await;
    assert_eq!(first, [part(b"one"), part(b"two")]);
    assert_eq!(node.asked(), [one, two]);

    let grown = read(&blobs, &node, &[one, three, two]).await;
    assert_eq!(grown, [part(b"one"), part(b"three"), part(b"two")]);
    assert_eq!(node.asked(), [three]);

    let again = read(&blobs, &node, &[three, one]).await;
    assert_eq!(again, [part(b"three"), part(b"one")]);
    assert!(node.asked().is_empty());
}

#[tokio::test]
async fn a_blob_the_node_does_not_hold_is_none_and_asked_for_again() {
    let home = tempfile::tempdir().unwrap();
    let blobs = begun(home.path(), plenty).await;
    let node = Node::holding(&[b"held"]);
    let [held, unheld] = [id(b"held"), id(b"unheld")];

    for asked in [vec![held, unheld], vec![unheld]] {
        let read = read(&blobs, &node, &[held, unheld]).await;
        assert_eq!(read, [part(b"held"), None]);
        assert_eq!(node.asked(), asked);
    }
}

#[tokio::test]
async fn an_answer_that_is_short_or_another_blob_is_refused_and_not_kept() {
    let home = tempfile::tempdir().unwrap();
    let blobs = begun(home.path(), plenty).await;
    let (one, _) = framed(b"one");
    let (_, other) = framed(b"other");

    for answer in [vec![], vec![Served::Held(other)]] {
        let answered = blobs.read_or_asked(&[one], |_| async { Ok(answer) }).await;
        let refusal = answered.err().expect("the answer is not the blob");
        assert_eq!(refusal.reason, reason::WRONG_STATE);
    }
    assert_eq!(files(home.path()), 0);
}

#[tokio::test]
async fn a_blob_its_node_could_not_serve_is_refused_with_the_nodes_own_reason() {
    let home = tempfile::tempdir().unwrap();
    let blobs = begun(home.path(), plenty).await;
    let unheld = Refusal::new(reason::NOT_FOUND, "this node does not hold it yet");
    let answer = vec![Served::Failed(unheld.clone())];
    let read = blobs.read(&[id(b"one")], |_| async { Ok(answer) }).await;
    assert_eq!(read, Err(unheld));
}

#[tokio::test]
async fn a_kept_blob_damaged_on_disk_is_asked_for_again_and_kept_anew() {
    let home = tempfile::tempdir().unwrap();
    let blobs = begun(home.path(), plenty).await;
    let node = Node::holding(&[b"one"]);
    let (one, whole) = framed(b"one");
    let (_, other) = framed(b"other");
    let file = home.path().join(FOLDER).join(blob::name_of(&one));

    read(&blobs, &node, &[one]).await;
    for damaged in [Some(&whole[..4]), Some(&other[..]), None] {
        node.asked();
        match damaged {
            Some(bytes) => fs::write(&file, bytes).unwrap(),
            None => fs::remove_file(&file).unwrap(),
        }
        assert_eq!(read(&blobs, &node, &[one]).await, [part(b"one")]);
        assert_eq!(node.asked(), [one]);
        assert_eq!(fs::read(&file).unwrap(), whole);
    }
}

#[tokio::test]
async fn a_blob_leaves_once_no_read_took_it_for_the_blocks_it_is_kept_unread() {
    let home = tempfile::tempdir().unwrap();
    let blobs = begun(home.path(), plenty).await;
    let node = Node::holding(&[b"one", b"two"]);
    let [one, two] = [id(b"one"), id(b"two")];
    read(&blobs, &node, &[one, two]).await;

    headed(&blobs, FIRST_HEAD + BLOCKS_KEPT_UNREAD).await;
    assert_eq!(files(home.path()), 2);
    read(&blobs, &node, &[one]).await;

    headed(&blobs, FIRST_HEAD + BLOCKS_KEPT_UNREAD + 1).await;
    assert_eq!(files(home.path()), 1);
    node.asked();
    read(&blobs, &node, &[one, two]).await;
    assert_eq!(node.asked(), [two]);
}

#[tokio::test]
async fn what_is_kept_never_outweighs_the_room_left_and_the_longest_unread_leaves_first() {
    static ROOM: AtomicU64 = AtomicU64::new(0);
    fn room(_: &Path) -> io::Result<u64> {
        Ok(ROOM.load(Ordering::Relaxed))
    }
    let home = tempfile::tempdir().unwrap();
    let blobs = begun(home.path(), room).await;
    let bodies = [[1; 40], [2; 40], [3; 40]];
    let large = [4; 400];
    let node = Node::holding(&[&bodies[0], &bodies[1], &bodies[2], &large]);
    let [one, two, three] = bodies.map(|body| id(&body));
    let each = framed(&bodies[0]).1.len() as u64;

    ROOM.store(3 * each, Ordering::Relaxed);
    read(&blobs, &node, &[one, two]).await;
    headed(&blobs, FIRST_HEAD + 1).await;
    read(&blobs, &node, &[one]).await;
    read(&blobs, &node, &[three]).await;
    read(&blobs, &node, &[id(&large)]).await;
    assert_eq!(files(home.path()), 2);

    ROOM.store(each / 2, Ordering::Relaxed);
    headed(&blobs, FIRST_HEAD + 2).await;
    assert_eq!(files(home.path()), 1);

    node.asked();
    ROOM.store(1 << 30, Ordering::Relaxed);
    read(&blobs, &node, &[one, two, three]).await;
    let asked = node.asked();
    assert!(asked.contains(&two), "the longest unread stayed: {asked:?}");
    assert_eq!(asked.len(), 2);
}

#[tokio::test]
async fn a_start_keeps_nothing_until_what_an_earlier_one_left_is_gone() {
    let home = tempfile::tempdir().unwrap();
    let node = Node::holding(&[b"one"]);
    let one = id(b"one");
    let earlier = begun(home.path(), plenty).await;
    read(&earlier, &node, &[one]).await;
    assert_eq!(node.asked(), [one]);

    let blobs = Blobs::kept_in(home.path(), plenty);
    read(&blobs, &node, &[one]).await;
    read(&blobs, &node, &[one]).await;
    assert_eq!(node.asked(), [one, one]);

    let (told, heads) = watch::channel(None);
    told.send_replace(Some(Head {
        height: FIRST_HEAD,
        id: [0; 32],
        time: 0,
    }));
    drop(told);
    blobs.tended(heads).await;
    assert_eq!(files(home.path()), 0);
    let folder = fs::metadata(home.path().join(FOLDER)).unwrap();
    assert_eq!(folder.permissions().mode() & 0o777, 0o700);

    read(&blobs, &node, &[one]).await;
    read(&blobs, &node, &[one]).await;
    assert_eq!(node.asked(), [one]);
}

#[tokio::test]
async fn a_disk_that_keeps_nothing_leaves_every_read_to_the_node() {
    let home = tempfile::tempdir().unwrap();
    let no_folder = home.path().join("a file");
    fs::write(&no_folder, b"").unwrap();
    let folder_gone = tempfile::tempdir().unwrap();
    let halos = [
        begun(&no_folder, plenty).await,
        begun(home.path(), no_room).await,
        begun(home.path(), unknown).await,
        begun(folder_gone.path(), plenty).await,
    ];
    fs::remove_dir_all(folder_gone.path().join(FOLDER)).unwrap();

    let node = Node::holding(&[b"one"]);
    let one = id(b"one");
    for blobs in halos {
        for _ in 0..2 {
            assert_eq!(read(&blobs, &node, &[one]).await, [part(b"one")]);
            assert_eq!(node.asked(), [one]);
        }
    }
}
