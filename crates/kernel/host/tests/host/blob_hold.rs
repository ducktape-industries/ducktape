use super::*;

fn hold(id: BlobId, line: &[u8]) -> Step {
    op(HostOp::BlobHold {
        id,
        line: line.to_vec(),
    })
}

fn release_prefix(prefix: &[u8]) -> Step {
    op(HostOp::BlobReleaseLines {
        prefix: prefix.to_vec(),
    })
}

async fn act(host: &mut Host<Ctx>, height: u64, program: &str, steps: Vec<Step>) -> host::Applied {
    let run = Submission {
        salt: Some(height),
        ..submit(program, script(steps))
    };
    host.apply(block(height, vec![run])).await.unwrap()
}

#[test]
fn existing_blob_holds_share_replace_release_and_rollback_on_the_callers_lines() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let founded = genesis(vec![
            founding("probe", PROBE, script(Vec::new())),
            founding("other", PROBE, script(Vec::new())),
        ]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let a = blob_id("chunk", b"a");
        let b = blob_id("chunk", b"b");
        act(
            &mut host,
            1,
            "probe",
            vec![put_blob("chunk", b"a"), put_blob("chunk", b"b")],
        )
        .await;
        let kept = act(
            &mut host,
            2,
            "other",
            vec![hold(a, b"file/a"), hold(a, b"file/a"), hold(a, b"file/b")],
        )
        .await;
        assert_eq!(
            replies(&kept.submissions[0]),
            vec![Reply::Host(HostReply::Done); 3]
        );
        act(&mut host, 3, "probe", vec![op(HostOp::BlobRelease(a))]).await;
        assert!(host.blobs().has(&a));
        let failed = act(
            &mut host,
            4,
            "other",
            vec![
                hold(b, b"file/a"),
                release_prefix(b"file/b"),
                Step::Fail("rollback".into()),
            ],
        )
        .await;
        assert!(matches!(
            failed.submissions[0].outcome,
            Outcome::Rejected(_)
        ));
        assert!(host.blobs().has(&a));
        assert_eq!(
            ask(&host, Layer::Confirmed, "other", read_blob(a)).await,
            blob_reply("chunk", b"a")
        );
        act(
            &mut host,
            5,
            "other",
            vec![hold(b, b"file/a"), release_prefix(b"file/b")],
        )
        .await;
        assert!(!host.blobs().has(&a));
        act(&mut host, 6, "probe", vec![op(HostOp::BlobRelease(b))]).await;
        assert!(host.blobs().has(&b));
        act(&mut host, 7, "other", vec![release_prefix(b"file/")]).await;
        assert!(!host.blobs().has(&b));
        assert!(
            host.view(Layer::Confirmed)
                .scan(BLOBS, &Scan::prefix(b"line/"))
                .unwrap()
                .is_empty()
        );
        assert!(
            host.view(Layer::Confirmed)
                .scan(BLOBS, &Scan::prefix(b"on/"))
                .unwrap()
                .is_empty()
        );
    });
}

#[test]
fn a_held_upload_can_gain_path_custody_without_rewriting_its_bundle() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let entry = blobs::Entry::of(&blob::frame("chunk", b"uploaded").unwrap()).unwrap();
        let id = entry.id;
        let put = Submission {
            salt: Some(1),
            ..submit("blobs", abi::encode(&blobs::Op::Put { blobs: vec![entry] }))
        };
        host.apply(block(
            1,
            vec![
                submit("probe", script(vec![put_blob("chunk", b"uploaded")])),
                put,
            ],
        ))
        .await
        .unwrap();
        let receipt = Submission {
            signer: b"v1".to_vec(),
            ..submit("blobs", abi::encode(&blobs::Op::Receipt { bundle: 0 }))
        };
        host.apply(block(2, vec![receipt])).await.unwrap();
        act(&mut host, 3, "probe", vec![op(HostOp::BlobRelease(id))]).await;
        assert_eq!(
            host.view(Layer::Confirmed)
                .get(BLOBS, &abi::encode(&id))
                .unwrap(),
            None
        );
        let before = host
            .view(Layer::Confirmed)
            .get("blobs", &blobs::bundle_key(0))
            .unwrap();
        assert!(before.is_some());
        let applied = act(&mut host, 4, "probe", vec![hold(id, b"file/chunk")]).await;
        assert_eq!(
            replies(&applied.submissions[0]),
            vec![Reply::Host(HostReply::Done)]
        );
        assert!(
            host.view(Layer::Confirmed)
                .get(BLOBS, &abi::encode(&id))
                .unwrap()
                .is_some()
        );
        assert_eq!(
            host.view(Layer::Confirmed)
                .get("blobs", &blobs::bundle_key(0))
                .unwrap(),
            before
        );
        assert_eq!(
            ask(&host, Layer::Confirmed, "probe", read_blob(id)).await,
            blob_reply("chunk", b"uploaded")
        );
        act(&mut host, 5, "probe", vec![release_prefix(b"file/")]).await;
        assert_eq!(
            host.view(Layer::Confirmed)
                .get(BLOBS, &abi::encode(&id))
                .unwrap(),
            None
        );
        assert!(host.blobs().has(&id));
    });
}

#[test]
fn a_bundle_its_putter_took_once_a_program_holds_its_blob_lets_that_programs_release_drop_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let stranger: &[u8] = b"stranger";
        let mut founded = standard();
        for program in &mut founded.programs {
            let is_identity = program.program == "identity";
            if is_identity {
                let held = vec![(SIGNER.to_vec(), ACCOUNT), (stranger.to_vec(), ACCOUNT + 1)];
                program.params = abi::encode(&held);
            }
        }
        let mut host = found(context, "net", dir.path(), founded).await;
        let entry = blobs::Entry::of(&blob::frame("chunk", b"uploaded").unwrap()).unwrap();
        let id = entry.id;
        let put = Submission {
            salt: Some(1),
            ..submit("blobs", abi::encode(&blobs::Op::Put { blobs: vec![entry] }))
        };
        host.apply(block(
            1,
            vec![
                submit("probe", script(vec![put_blob("chunk", b"uploaded")])),
                put,
            ],
        ))
        .await
        .unwrap();
        let receipt = Submission {
            signer: b"v1".to_vec(),
            ..submit("blobs", abi::encode(&blobs::Op::Receipt { bundle: 0 }))
        };
        host.apply(block(2, vec![receipt])).await.unwrap();
        act(&mut host, 3, "probe", vec![op(HostOp::BlobRelease(id))]).await;
        let take = |height: u64| Submission {
            salt: Some(height),
            ..submit("blobs", abi::encode(&blobs::Op::Taken { blobs: vec![id] }))
        };
        let indexed = |host: &Host<Ctx>| {
            host.view(Layer::Confirmed)
                .get("blobs", &blobs::index_key(&id, 0))
                .unwrap()
                .is_some()
        };
        host.apply(block(4, vec![take(4)])).await.unwrap();
        assert!(indexed(&host), "no program holds it, so its bundle keeps it");
        assert!(host.blobs().has(&id));
        act(&mut host, 5, "probe", vec![hold(id, b"file/chunk")]).await;
        let by_another_account = Submission {
            signer: stranger.to_vec(),
            ..take(6)
        };
        let other = host.apply(block(6, vec![by_another_account])).await.unwrap();
        assert!(matches!(
            other.submissions[0].outcome,
            Outcome::Applied { .. }
        ));
        assert!(indexed(&host), "only its putter ends a bundle's custody");
        host.apply(block(7, vec![take(7)])).await.unwrap();
        assert!(!indexed(&host));
        assert_eq!(
            ask(&host, Layer::Confirmed, "probe", read_blob(id)).await,
            blob_reply("chunk", b"uploaded")
        );
        act(&mut host, 8, "probe", vec![release_prefix(b"file/")]).await;
        assert!(!host.blobs().has(&id));
    });
}

#[test]
fn an_unreadable_id_is_not_adopted_and_queries_cannot_create_custody() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let id = blob_id("chunk", b"not held");
        let applied = act(&mut host, 1, "probe", vec![hold(id, b"file/chunk")]).await;
        let held_replies = replies(&applied.submissions[0]);
        let [Reply::Host(HostReply::Refused(refusal))] = held_replies.as_slice() else {
            panic!("an unheld ID must be refused")
        };
        assert_eq!(refusal.reason, reason::NOT_FOUND);
        let replies = ask(
            &host,
            Layer::Confirmed,
            "probe",
            vec![hold(id, b"file/chunk")],
        )
        .await;
        let [Reply::Host(HostReply::Refused(refusal))] = replies.as_slice() else {
            panic!("queries cannot hold blobs")
        };
        assert_eq!(refusal.reason, reason::UNSUPPORTED);
        assert_eq!(
            host.view(Layer::Confirmed)
                .get(BLOBS, &abi::encode(&id))
                .unwrap(),
            None
        );
        assert!(
            host.view(Layer::Confirmed)
                .scan(BLOBS, &Scan::prefix(b"line/"))
                .unwrap()
                .is_empty()
        );
    });
}
