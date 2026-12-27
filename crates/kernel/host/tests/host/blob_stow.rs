use abi::open::Open;
use abi::stowed::{HeldAs, Readers, Stowage, Stowed, Unstowed};
use blobs::storage::{Kept, STOWING, Storage, Stowing};

use super::*;

const LABEL: [u8; 32] = [1; 32];

fn hold(id: BlobId, line: &[u8]) -> Step {
    op(HostOp::BlobHold {
        id,
        line: line.to_vec(),
    })
}

fn unread(kind: &str) -> Step {
    op(HostOp::BlobUnread { kind: kind.into() })
}

fn stow(blobs: &[(BlobId, &str)]) -> Step {
    let blobs = blobs.iter().map(|(id, kind)| Unstowed {
        id: *id,
        kind: (*kind).into(),
        len: 1,
    });
    op(HostOp::BlobStow {
        blobs: blobs.collect(),
    })
}

/// The row the blobs program writes once the network lists a storage.
fn first_storage() -> Step {
    let stowing = Stowing::Past {
        after: None,
        kinds: 0,
    };
    set(STOWING, &abi::encode(&stowing))
}

/// A network whose blobs role a scripted program fills, so a test writes that program's rows.
fn scripted() -> Genesis {
    let mut founded = genesis(vec![
        founding("probe", PROBE, script(Vec::new())),
        founding("other", PROBE, script(Vec::new())),
    ]);
    for founding in &mut founded.programs {
        if founding.program == "blobs" {
            founding.code = PROBE.to_vec();
            founding.params = script(Vec::new());
        }
    }
    founded
}

async fn act(host: &mut Host<Ctx>, height: u64, program: &str, steps: Vec<Step>) -> Vec<Reply> {
    let run = Submission {
        salt: Some(height),
        ..submit(program, script(steps))
    };
    let applied = host.apply(block(height, vec![run])).await.unwrap();
    replies(&applied.submissions[0])
}

fn stands(host: &Host<Ctx>, id: BlobId) -> Option<Stowed> {
    host.source().stowed(&id).unwrap()
}

fn chunk(since: u64, holding: HeldAs) -> Option<Stowed> {
    Some(Stowed {
        kind: "chunk".into(),
        len: 1,
        since,
        holding,
    })
}

async fn readers(host: &Host<Ctx>) -> Vec<String> {
    let asked = vec![op(HostOp::BlobReaders)];
    let answered = ask(host, Layer::Confirmed, "probe", asked).await;
    let [Reply::Host(HostReply::Value(Some(readers)))] = answered.as_slice() else {
        panic!("the readers were due: {answered:?}")
    };
    let readers: Open<Readers> = abi::decode(readers).unwrap();
    readers.read().unwrap().programs
}

fn refused(replies: &[Reply]) -> &str {
    let [Reply::Host(HostReply::Refused(refusal))] = replies else {
        panic!("a refusal was due: {replies:?}")
    };
    &refusal.reason
}

/// Has the node let go of every body it may, once the storage said it has these.
fn let_go(host: &Host<Ctx>, said: &[Kept]) {
    let stows = host.blobs().stows();
    let rule = blob::stows::Rule {
        listed: vec![LABEL],
        copies: 1,
    };
    let weigh = || {
        let mut page = stows.unweighed(64).unwrap();
        let let_go = stows.weigh(&mut page, &rule, |id| host.blobs().has(id));
        let height = stows.height().unwrap().unwrap();
        let retention = host.blobs().retention();
        retention.keep(&let_go.unwrap(), height).unwrap();
        stows.weighed(&page).unwrap();
    };
    weigh();
    stows.said(&LABEL, said).unwrap();
    weigh();
}

#[test]
fn a_kind_no_block_reads_is_refused_to_blocks_once_the_network_lists_a_storage() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), scripted()).await;
        let before = blob_id("chunk", b"a");
        let said = vec![unread("chunk"), put_blob("chunk", b"a")];
        act(&mut host, 1, "probe", said).await;
        assert_eq!(stands(&host, before), None);
        let read = act(&mut host, 2, "probe", read_blob(before)).await;
        assert_eq!(read, blob_reply("chunk", b"a"), "no storage is listed yet");

        act(&mut host, 3, "blobs", vec![first_storage()]).await;
        let (chunk_b, note) = (blob_id("chunk", b"b"), blob_id("note", b"b"));
        let puts = vec![put_blob("chunk", b"b"), put_blob("note", b"b")];
        act(&mut host, 4, "probe", puts).await;
        assert_eq!(stands(&host, chunk_b), chunk(4, HeldAs::Unread));
        assert_eq!(stands(&host, note), None);
        let read = act(&mut host, 5, "probe", read_blob(note)).await;
        assert_eq!(read, blob_reply("note", b"b"));
        let read = act(&mut host, 6, "probe", read_blob(chunk_b)).await;
        assert_eq!(refused(&read), reason::WRONG_STATE);
        let stat = act(&mut host, 7, "probe", vec![op(HostOp::BlobStat(chunk_b))]).await;
        let header = BlobHeader {
            kind: "chunk".into(),
            len: 1,
        };
        assert_eq!(stat, vec![Reply::Host(HostReply::BlobHeader(Some(header)))]);
        let asked = ask(&host, Layer::Confirmed, "probe", read_blob(chunk_b)).await;
        assert_eq!(asked, blob_reply("chunk", b"b"), "a query reads it");
    });
}

#[test]
fn what_was_held_before_the_first_storage_is_stowed_by_the_blobs_program_alone_and_no_body_read() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), scripted()).await;
        let bodies: [&[u8]; 3] = [b"a", b"b", b"c"];
        let mut ids = bodies.map(|body| blob_id("chunk", body)).to_vec();
        ids.sort();
        let note = blob_id("note", b"a");
        let mut held = Vec::from(bodies.map(|body| put_blob("chunk", body)));
        held.extend([put_blob("note", b"a"), unread("chunk")]);
        act(&mut host, 1, "probe", held).await;
        act(&mut host, 2, "blobs", vec![first_storage()]).await;
        let to_look_at = |host: &Host<Ctx>, after: Option<&BlobId>, limit| {
            let (blobs, last) = host.source().unstowed_past(after, limit).unwrap();
            let all_of_a_chunk = blobs.iter().all(|(_, kinds)| *kinds == ["chunk"]);
            assert!(all_of_a_chunk);
            (
                blobs.into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
                last,
            )
        };
        let mut all = [&ids[..], &[note]].concat();
        all.sort();
        assert_eq!(to_look_at(&host, None, 64), (all.clone(), None));
        let (mut paged, mut after) = to_look_at(&host, None, 2);
        while let Some(last) = after {
            let (page, next) = to_look_at(&host, Some(&last), 2);
            assert!(
                next.is_none_or(|next| next > last),
                "a page goes on past the last one"
            );
            paged.extend(page);
            after = next;
        }
        assert_eq!(
            paged, all,
            "the pages, whatever else they pass, name each once"
        );

        let chunks: Vec<_> = ids.iter().map(|id| (*id, "chunk")).collect();
        let meddling = act(&mut host, 3, "probe", vec![stow(&chunks)]).await;
        assert_eq!(refused(&meddling), reason::UNAUTHORIZED);
        let nowhere = (blob_id("chunk", b"let go of since"), "chunk");
        let page = stow(&[chunks[0], (note, "note"), nowhere]);
        let first = act(&mut host, 4, "blobs", vec![page]).await;
        assert_eq!(first, vec![Reply::Host(HostReply::Done)]);
        act(&mut host, 5, "blobs", vec![stow(&chunks)]).await;
        assert_eq!(stands(&host, ids[0]), chunk(4, HeldAs::Unread));
        assert_eq!(stands(&host, ids[1]), chunk(5, HeldAs::Unread));
        assert_eq!(stands(&host, ids[2]), chunk(5, HeldAs::Unread));
        assert_eq!(stands(&host, note), None, "no holder says its kind");
        assert_eq!(stands(&host, nowhere.0), None);
        assert_eq!(to_look_at(&host, None, 64).0, [note]);
    });
}

#[test]
fn a_node_that_never_had_a_body_holds_it_by_what_its_upload_says() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let framed = blob::frame("chunk", b"a").unwrap();
        let entry = blobs::Entry::of(&framed).unwrap();
        let id = entry.id;
        let nas = Storage {
            name: "nas".into(),
            label: LABEL,
            program: "folder".into(),
            node: Vec::new(),
            lane: "folder/bodies".into(),
        };
        let to_blobs = |op: blobs::Op| submit("blobs", abi::encode(&op));
        let frames = vec![
            submit("probe", script(vec![unread("chunk")])),
            to_blobs(blobs::Op::List { storage: nas }),
            to_blobs(blobs::Op::Put { blobs: vec![entry] }),
        ];
        host.apply(block(1, frames)).await.unwrap();
        let receipt = Submission {
            signer: b"v1".to_vec(),
            ..to_blobs(blobs::Op::Receipt { bundle: 0 })
        };
        host.apply(block(2, vec![receipt])).await.unwrap();
        let held = act(&mut host, 3, "probe", vec![hold(id, b"file/a")]).await;
        assert_eq!(held, vec![Reply::Host(HostReply::Done)]);
        assert!(!host.blobs().has(&id).unwrap());
        assert_eq!(stands(&host, id), chunk(3, HeldAs::Unread));
    });
}

#[test]
fn a_program_whose_blocks_read_what_a_storage_would_refuse_them_is_named_until_it_runs_other_code()
{
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut founded = standard();
        founded
            .programs
            .push(founding("other", PROBE, script(Vec::new())));
        let mut host = found(context, "net", dir.path(), founded).await;
        let (a, note) = (blob_id("chunk", b"a"), blob_id("note", b"a"));
        let puts = vec![
            unread("chunk"),
            put_blob("chunk", b"a"),
            put_blob("note", b"a"),
        ];
        act(&mut host, 1, "probe", puts).await;
        let mut steps = read_blob(a);
        steps.push(Step::Fail("rolled back".into()));
        let rolled_back = submit("probe", script(steps));
        host.apply(block(
            2,
            vec![submit("probe", script(read_blob(note))), rolled_back],
        ))
        .await
        .unwrap();
        ask(&host, Layer::Confirmed, "probe", read_blob(a)).await;
        assert!(
            readers(&host).await.is_empty(),
            "no block of either reads it"
        );
        act(&mut host, 3, "other", read_blob(a)).await;
        assert_eq!(readers(&host).await, ["other"]);

        let framed = blob::frame("program", PROBE_BATCH).unwrap();
        let code = blob::id_of(HashKind::Sha256, &framed).unwrap();
        let updated = submit("programs", change("other", code, script(Vec::new())));
        let frames = vec![
            submit("probe", script(vec![put_blob("program", PROBE_BATCH)])),
            updated,
        ];
        host.apply(block(4, frames)).await.unwrap();
        act(&mut host, 5, "probe", Vec::new()).await;
        assert!(readers(&host).await.is_empty(), "it runs other code");
        act(&mut host, 6, "other", read_blob(a)).await;
        assert_eq!(readers(&host).await, ["other"]);
    });
}

#[test]
fn an_answer_out_of_a_body_asked_again_names_the_asker_and_ends_with_the_blob() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut founded = standard();
        for asker in ["other", "third"] {
            let asker = founding(asker, PROBE, script(Vec::new()));
            founded.programs.push(asker);
        }
        let mut host = found(context, "net", dir.path(), founded).await;
        let a = blob_id("chunk", b"a");
        let asks = || {
            op(HostOp::Query {
                program: "probe".into(),
                request: script(read_blob(a)),
            })
        };
        let sent = |salt, program: &str, steps| Submission {
            salt: Some(salt),
            ..submit(program, script(steps))
        };
        let told = |receipt: &Receipt| match replies(receipt).as_slice() {
            [Reply::Host(HostReply::Query(Ok(answer)))] => answers(answer),
            told => panic!("an answer was due: {told:?}"),
        };
        act(&mut host, 1, "probe", vec![put_blob("chunk", b"a")]).await;

        let said_between = vec![
            sent(20, "other", vec![asks()]),
            sent(21, "probe", vec![unread("chunk")]),
            sent(22, "other", vec![asks()]),
        ];
        host.apply(block(2, said_between)).await.unwrap();
        assert_eq!(readers(&host).await, ["other"]);

        let rolled_back = vec![asks(), Step::Fail("rolled back".into())];
        let undone_and_again = vec![
            sent(30, "third", rolled_back),
            sent(31, "third", vec![asks()]),
        ];
        host.apply(block(3, undone_and_again)).await.unwrap();
        assert_eq!(readers(&host).await, ["other", "third"]);

        let released_between = vec![
            sent(40, "other", vec![asks()]),
            sent(41, "probe", vec![op(HostOp::BlobRelease(a))]),
            sent(42, "other", vec![asks()]),
        ];
        let applied = host.apply(block(4, released_between)).await.unwrap();
        assert_eq!(told(&applied.submissions[0]), blob_reply("chunk", b"a"));
        assert_eq!(told(&applied.submissions[2]), no_blob_reply());
    });
}

#[test]
fn a_node_lets_go_of_a_body_a_storage_has_and_a_query_reads_the_one_it_is_lent() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), scripted()).await;
        act(&mut host, 1, "blobs", vec![first_storage()]).await;
        let id = blob_id("chunk", b"a");
        let puts = vec![unread("chunk"), put_blob("chunk", b"a")];
        act(&mut host, 2, "probe", puts).await;
        act(&mut host, 3, "probe", Vec::new()).await;
        assert!(swept(&host).has(&id).unwrap());
        let_go(&host, &[Kept { id, since: 2 }]);
        act(&mut host, 4, "probe", Vec::new()).await;
        assert!(!swept(&host).has(&id).unwrap());
        assert_eq!(host.source().missing_blobs().unwrap(), Vec::new());
        let read = act(&mut host, 5, "probe", read_blob(id)).await;
        assert_eq!(refused(&read), reason::WRONG_STATE);

        let origin = || Origin::External(SIGNER.to_vec());
        let request = || script(read_blob(id));
        let framed = blob::frame("chunk", b"a").unwrap();
        let members = Carrier::to(&host, BTreeMap::from([(id, framed)]));
        let lacked = (host.source().bringing(&*members))
            .queried(Layer::Confirmed, TIME, origin(), "probe", request())
            .await;
        assert!(matches!(lacked, Err(Error::BlobUnavailable(lacked)) if lacked == id));
        assert!(members.asked().is_empty(), "no member need have it");
        let mut lent = blob::Stage::default();
        lent.lend(id, blob::frame("chunk", b"a").unwrap());
        let read = (host.source())
            .queried_with(&lent, Layer::Confirmed, TIME, origin(), "probe", request())
            .await
            .unwrap();
        assert_eq!(answers(&read.answer.unwrap()), blob_reply("chunk", b"a"));
    });
}

#[test]
fn a_query_that_may_be_lent_bodies_names_every_one_it_lacks_in_one_run() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), scripted()).await;
        act(&mut host, 1, "blobs", vec![first_storage()]).await;
        let bodies: [&[u8]; 3] = [b"a", b"bb", b"ccc"];
        let ids = bodies.map(|body| blob_id("chunk", body));
        let mut puts = vec![unread("chunk")];
        puts.extend(bodies.map(|body| put_blob("chunk", body)));
        act(&mut host, 2, "probe", puts).await;
        act(&mut host, 3, "probe", Vec::new()).await;
        assert!(swept(&host).has(&ids[0]).unwrap());
        let_go(&host, &ids.map(|id| Kept { id, since: 2 }));
        act(&mut host, 4, "probe", Vec::new()).await;
        assert!(!swept(&host).has(&ids[0]).unwrap());

        let mut lent = blob::Stage::default();
        let script = script(ids.into_iter().flat_map(read_blob).collect());
        let origin = || Origin::External(SIGNER.to_vec());
        let source = host.source();
        let asked = |lent: blob::Stage| {
            let (source, script) = (&source, script.clone());
            async move {
                (source.queried_with(&lent, Layer::Confirmed, TIME, origin(), "probe", script))
                    .await
            }
        };
        let Err(Error::Unlent { first, also }) = asked(lent.clone()).await else {
            panic!("it answered over bodies it was not lent")
        };
        assert_eq!((first, also), (ids[0], BTreeSet::from([ids[1], ids[2]])));
        lent.lend(ids[0], blob::frame("chunk", bodies[0]).unwrap());
        lent.lend(ids[2], blob::frame("chunk", bodies[2]).unwrap());
        let Err(Error::Unlent { first, also }) = asked(lent.clone()).await else {
            panic!("it answered over a body it was not lent")
        };
        assert_eq!((first, also), (ids[1], BTreeSet::new()));
        lent.lend(ids[1], blob::frame("chunk", bodies[1]).unwrap());
        let read = asked(lent).await.unwrap();
        let replies = bodies.map(|body| blob_reply("chunk", body)).concat();
        assert_eq!(answers(&read.answer.unwrap()), replies);
    });
}

#[test]
fn how_a_node_is_with_its_bodies_is_answered_to_a_query_and_refused_to_a_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), scripted()).await;
        act(&mut host, 1, "blobs", vec![first_storage()]).await;
        let id = blob_id("chunk", b"a");
        let puts = vec![unread("chunk"), put_blob("chunk", b"a")];
        act(&mut host, 2, "probe", puts).await;
        let_go(&host, &[Kept { id, since: 2 }]);
        let stowage = || vec![op(HostOp::BlobStowage)];
        let told = act(&mut host, 3, "probe", stowage()).await;
        assert_eq!(refused(&told), reason::WRONG_STATE);
        let answered = ask(&host, Layer::Confirmed, "probe", stowage()).await;
        let [Reply::Host(HostReply::Value(Some(stowage)))] = answered.as_slice() else {
            panic!("a query hears it: {answered:?}")
        };
        let stowage: Open<Stowage> = abi::decode(stowage).unwrap();
        let stowage = stowage.read().unwrap();
        assert_eq!((stowage.here.blobs, stowage.gone.blobs), (0, 1));
        assert_eq!(stowage.gone.bytes, 1);
        let at = stowage.storages[0].read().unwrap();
        assert_eq!((at.label, at.has), (LABEL, stowage.gone));
    });
}

#[test]
fn a_body_members_may_have_let_go_of_is_read_by_blocks_again_only_where_its_bytes_are_put() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), scripted()).await;
        act(&mut host, 1, "blobs", vec![first_storage()]).await;
        let id = blob_id("chunk", b"a");
        let puts = vec![unread("chunk"), put_blob("chunk", b"a")];
        act(&mut host, 2, "probe", puts).await;

        act(&mut host, 3, "other", vec![hold(id, b"file/a")]).await;
        assert_eq!(stands(&host, id), chunk(2, HeldAs::Unread));
        let read = act(&mut host, 4, "other", read_blob(id)).await;
        assert_eq!(refused(&read), reason::WRONG_STATE);

        act(&mut host, 5, "other", vec![put_blob("chunk", b"a")]).await;
        assert_eq!(stands(&host, id), chunk(2, HeldAs::Read));
        let read = act(&mut host, 6, "probe", read_blob(id)).await;
        assert_eq!(read, blob_reply("chunk", b"a"));

        act(&mut host, 7, "other", vec![op(HostOp::BlobRelease(id))]).await;
        assert_eq!(stands(&host, id), chunk(2, HeldAs::Unread));
        act(&mut host, 8, "probe", vec![op(HostOp::BlobRelease(id))]).await;
        assert_eq!(stands(&host, id), None, "no upload names it");
        act(&mut host, 9, "probe", vec![put_blob("chunk", b"a")]).await;
        assert_eq!(stands(&host, id), chunk(9, HeldAs::Unread), "anew");
    });
}

#[test]
fn a_body_an_upload_still_names_outlives_its_last_holder_until_that_upload_ends() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), scripted()).await;
        let id = blob_id("chunk", b"a");
        let index = blobs::index_key(&id, 0);
        let listed = vec![first_storage(), set(&index, b"")];
        act(&mut host, 1, "blobs", listed).await;
        let puts = vec![unread("chunk"), put_blob("chunk", b"a")];
        act(&mut host, 2, "probe", puts).await;
        let release = || vec![op(HostOp::BlobRelease(id))];
        act(&mut host, 3, "probe", release()).await;
        assert_eq!(stands(&host, id), chunk(2, HeldAs::Uploaded));

        act(&mut host, 4, "other", vec![hold(id, b"file/a")]).await;
        assert_eq!(stands(&host, id), chunk(2, HeldAs::Unread));
        let lines = op(HostOp::BlobReleaseLines {
            prefix: b"file/".to_vec(),
        });
        act(&mut host, 5, "other", vec![lines]).await;
        assert_eq!(stands(&host, id), chunk(2, HeldAs::Uploaded));

        let ended = vec![op(HostOp::Delete(index)), op(HostOp::BlobRelease(id))];
        act(&mut host, 6, "blobs", ended).await;
        assert_eq!(stands(&host, id), None);
    });
}
