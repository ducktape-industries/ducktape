use super::preparation::{one_preparation, prepare, prepared};
use super::*;
use host::Responder;

fn pin(host: &mut Host<Ctx>, from: u64, key: &'static [u8]) {
    host.set_preparation_responder(Some(Responder {
        from,
        key: key.to_vec(),
    }));
}

/// Who answers a read or a preparation at a height, read from that height's responders.
trait Answering {
    fn reader(&self, id: u64, made: u64, height: u64) -> Result<Option<Vec<u8>>, host::Error>;
    fn preparer(&self, id: u64, made: u64, height: u64) -> Result<Option<Vec<u8>>, host::Error>;
}

impl Answering for host::Source<'_, Ctx> {
    fn reader(&self, id: u64, made: u64, height: u64) -> Result<Option<Vec<u8>>, host::Error> {
        let responders = self.responders(height)?;
        Ok(responders
            .and_then(|responders| responders.readers(id, made).first().map(|key| key.to_vec())))
    }

    fn preparer(&self, id: u64, made: u64, height: u64) -> Result<Option<Vec<u8>>, host::Error> {
        let responders = self.responders(height)?;
        Ok(responders.and_then(|responders| {
            responders
                .preparers(id, made)
                .first()
                .map(|key| key.to_vec())
        }))
    }
}

#[test]
fn preparation_pin_names_who_prepares_first_but_not_who_reads() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let members = [V1.to_vec(), V2.to_vec(), b"v3".to_vec()];
        let mut host = found(context, dir.path(), &[V1, V2, b"v3"]).await;
        pin(&mut host, 1, V1);
        for id in 0..members.len() as u64 {
            assert_eq!(host.source().preparer(id, 1, 1).unwrap(), Some(V1.to_vec()));
            assert_eq!(
                host.source().reader(id, 1, 1).unwrap().as_deref(),
                reads::assigned(id, &members)
            );
            let snapshot = host.snapshot().unwrap();
            assert_eq!(
                snapshot.clone().source().preparer(id, 1, 1).unwrap(),
                Some(V1.to_vec())
            );
        }
        let mut remaining = std::collections::BTreeSet::from([1, 2]);
        let mut height = 1;
        while !remaining.is_empty() {
            apply(
                &mut host,
                height,
                vec![prepare(
                    format!("actual captured bytes {height}").as_bytes(),
                    4,
                )],
            )
            .await;
            let (id, row) = one_preparation(&host);
            remaining.remove(&(id % members.len() as u64));
            assert_eq!(
                host.source().preparer(id, row.made, height).unwrap(),
                Some(V1.to_vec())
            );
            let failure = Refusal::new(reason::INVALID_INPUT, "pinned responder");
            let answered = apply(
                &mut host,
                height + 1,
                vec![prepared(V1, id, height, Err(failure.clone()))],
            )
            .await;
            applied(&answered.submissions[0]);
            assert_eq!(
                finished(&answered.submissions[0]).answers,
                vec![Err(failure)]
            );
            height += 2;
        }
    });
}

#[test]
fn preparation_pin_keeps_pre_cutover_asked_and_putting_rows_completable() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let members = [V1.to_vec(), V2.to_vec()];
        let mut host = found(context.child("found"), dir.path(), &[V1, V2]).await;
        pin(&mut host, 3, b"missing");
        apply(&mut host, 1, vec![prepare(b"before activation", 4)]).await;
        let (id, row) = one_preparation(&host);
        let assigned = reads::assigned(id, &members).unwrap();
        assert_eq!(
            host.source().preparer(id, row.made, 3).unwrap().as_deref(),
            Some(assigned)
        );
        let reply = entry(8, 30);
        let product = abi::role::reads::Product {
            reply: reply.clone(),
            produced: vec![entry(9, 20)],
        };
        apply(&mut host, 2, Vec::new()).await;
        host.close().await.unwrap();
        drop(host);
        let mut host = Host::open(context.child("asked"), "net", dir.path(), TIME)
            .await
            .unwrap();
        pin(&mut host, 3, b"missing");
        let answered = apply(&mut host, 3, vec![prepared(assigned, id, 1, Ok(product))]).await;
        applied(&answered.submissions[0]);
        let (_, row) = one_preparation(&host);
        let abi::role::reads::PreparationState::Putting { bundle, read, .. } = row.state else {
            panic!("putting");
        };
        assert_eq!(
            host.source().preparer(id, row.made, 4).unwrap().as_deref(),
            Some(assigned)
        );
        apply(&mut host, 4, vec![receipt(V1, bundle), receipt(V2, bundle)]).await;
        host.close().await.unwrap();
        drop(host);
        let mut host = Host::open(context.child("putting"), "net", dir.path(), TIME)
            .await
            .unwrap();
        pin(&mut host, 3, b"missing");
        let completed = apply(&mut host, 5, vec![ready(b"anyone", id)]).await;
        applied(&completed.submissions[0]);
        assert_eq!(
            finished(&completed.submissions[0]).answers,
            vec![Ok(abi::encode(&read))]
        );
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_pin_that_names_no_validator_leaves_who_answers_as_it_was() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let members = [V1.to_vec(), V2.to_vec()];
        let mut host = found(context, dir.path(), &[V1, V2]).await;
        pin(&mut host, 1, b"absent");
        host.set_read_responder(Some(Responder {
            from: 1,
            key: b"absent".to_vec(),
        }));
        for id in 0..members.len() as u64 {
            let ordinary = reads::assigned(id, &members).map(<[u8]>::to_vec);
            assert_eq!(host.source().preparer(id, 1, 1).unwrap(), ordinary);
            assert_eq!(host.source().reader(id, 1, 1).unwrap(), ordinary);
        }
        apply(&mut host, 1, vec![prepare(b"served all the same", 4)]).await;
        let (id, _) = one_preparation(&host);
        let failure = Refusal::new(reason::INVALID_INPUT, "answered");
        let answers = vec![prepared(V2, id, 1, Err(failure.clone()))];
        let block = apply(&mut host, 2, answers).await;
        assert_eq!(finished(&block.submissions[0]).answers, vec![Err(failure)]);
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn preparation_pin_does_not_change_pre_cutover_replay_roots() {
    deterministic::Runner::default().start(|context| async move {
        let old_dir = tempfile::tempdir().unwrap();
        let new_dir = tempfile::tempdir().unwrap();
        let mut old = Host::found(
            context.child("old"),
            "old",
            old_dir.path(),
            block_id(0),
            genesis(&[V1, V2]),
        )
        .await
        .unwrap()
        .0;
        let mut new = Host::found(
            context.child("new"),
            "new",
            new_dir.path(),
            block_id(0),
            genesis(&[V1, V2]),
        )
        .await
        .unwrap()
        .0;
        pin(&mut new, 3, b"missing");
        let a = apply(&mut old, 1, vec![prepare(b"historical product", 4)]).await;
        let b = apply(&mut new, 1, vec![prepare(b"historical product", 4)]).await;
        assert_eq!(a.root, b.root);
        let (id, _) = one_preparation(&old);
        let members = [V1.to_vec(), V2.to_vec()];
        let signer = reads::assigned(id, &members).unwrap();
        let product = abi::role::reads::Product {
            reply: entry(8, 30),
            produced: vec![entry(9, 20)],
        };
        let a = apply(
            &mut old,
            2,
            vec![prepared(signer, id, 1, Ok(product.clone()))],
        )
        .await;
        let b = apply(&mut new, 2, vec![prepared(signer, id, 1, Ok(product))]).await;
        assert_eq!(a.root, b.root);
        let (_, row) = one_preparation(&old);
        let abi::role::reads::PreparationState::Putting { bundle, .. } = row.state else {
            panic!("putting");
        };
        let a = apply(&mut old, 3, vec![receipt(V1, bundle), receipt(V2, bundle)]).await;
        let b = apply(&mut new, 3, vec![receipt(V1, bundle), receipt(V2, bundle)]).await;
        assert_eq!(a.root, b.root);
        let a = apply(&mut old, 4, vec![ready(b"anyone", id)]).await;
        let b = apply(&mut new, 4, vec![ready(b"anyone", id)]).await;
        assert_eq!(a.root, b.root);
        assert_eq!(a.submissions, b.submissions);
    });
}

#[test]
fn a_pinned_validator_that_does_not_answer_leaves_it_to_the_others() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1, V2]).await;
        pin(&mut host, 1, V1);
        apply(&mut host, 1, vec![prepare(b"its first worker stopped", 4)]).await;
        let (id, row) = one_preparation(&host);
        let responders = host.source().responders(2).unwrap().unwrap();
        assert_eq!(responders.preparers(id, row.made), vec![V1, V2]);
        let failure = Refusal::new(reason::INVALID_INPUT, "answered by the next");
        let answers = vec![prepared(V2, id, 1, Err(failure.clone()))];
        let block = apply(&mut host, 2, answers).await;
        assert_eq!(finished(&block.submissions[0]).answers, vec![Err(failure)]);
        assert!(host.source().preparations().unwrap().is_empty());
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn read_pin_names_who_answers_first_the_reads_made_from_its_height() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let members = [V1.to_vec(), V2.to_vec(), b"v3".to_vec()];
        let mut host = found(context, dir.path(), &[V1, V2, b"v3"]).await;
        host.set_read_responder(Some(Responder {
            from: 2,
            key: V1.to_vec(),
        }));
        for id in 0..members.len() as u64 {
            assert_eq!(
                host.source().reader(id, 1, 1).unwrap().as_deref(),
                reads::assigned(id, &members)
            );
            assert_eq!(host.source().reader(id, 2, 2).unwrap(), Some(V1.to_vec()));
            let snapshot = host.snapshot().unwrap();
            assert_eq!(
                snapshot.clone().source().reader(id, 2, 2).unwrap(),
                Some(V1.to_vec())
            );
            assert_eq!(
                snapshot.source().reader(id, 1, 1).unwrap().as_deref(),
                reads::assigned(id, &members)
            );
        }
        let failure = Refusal::new(reason::INVALID_INPUT, "answered");
        apply(&mut host, 1, vec![read(b"made before the pin")]).await;
        let (early, _) = one_read(&host);
        let elected = reads::assigned(early, &members).unwrap().to_vec();
        let answered = apply(
            &mut host,
            2,
            vec![answer_at(&elected, early, 1, Err(failure.clone()))],
        )
        .await;
        applied(&answered.submissions[0]);
        assert!(open_reads(&host).is_empty());
        let mut remaining = std::collections::BTreeSet::from([1, 2]);
        let mut height = 3;
        while !remaining.is_empty() {
            let query = format!("made under the pin at {height}");
            apply(&mut host, height, vec![read(query.as_bytes())]).await;
            let (id, row) = one_read(&host);
            assert_eq!(row.made, height);
            remaining.remove(&(id % members.len() as u64));
            let accepted = apply(
                &mut host,
                height + 1,
                vec![answer_at(V1, id, height, Err(failure.clone()))],
            )
            .await;
            applied(&accepted.submissions[0]);
            assert!(open_reads(&host).is_empty());
            height += 2;
        }
    });
}
