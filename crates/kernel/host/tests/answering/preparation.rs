use super::*;
use abi::kernel::programs;
use abi::role::reads::{PreparationRow, PreparationState, Product};
use fixture_programs::Change;

pub(super) fn prepare(body: &[u8], chunk_bytes: u64) -> Submission {
    let asked = Op::Prepare {
        body: body.to_vec(),
        hash: abi::HashKind::Sha256,
        kind: "chunk".into(),
        chunk_bytes,
    };
    let plan = Plan {
        target: reads::PROGRAM.into(),
        acting: None,
        carried: false,
        asks: vec![abi::encode(&asked)],
        together: false,
        kept: 0,
        fail: false,
        spin: false,
    };
    signed(SIGNER, "awaiter", abi::encode(&plan))
}

pub(super) fn one_preparation(host: &Host<Ctx>) -> (u64, PreparationRow) {
    let prefix = b"prepare/";
    let rows = host
        .view(Layer::Confirmed)
        .scan(PARKED, &Scan::prefix(prefix))
        .unwrap();
    let [row] = rows.as_slice() else {
        panic!("one preparation is open");
    };
    let id = u64::from_be_bytes(row.key[prefix.len()..].try_into().unwrap());
    (id, abi::decode(&row.value).unwrap())
}

pub(super) fn prepared(
    signer: &[u8],
    id: u64,
    at: u64,
    outcome: Result<Product, Refusal>,
) -> Submission {
    signed(
        signer,
        reads::PROGRAM,
        abi::encode(&Op::PreparedAnswer { id, at, outcome }),
    )
}

#[test]
fn preparation_is_its_own_record_and_only_a_validator_can_complete_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1, V2]).await;
        apply(&mut host, 1, vec![prepare(b"captured bytes", 4)]).await;
        assert!(open_reads(&host).is_empty());
        let (id, row) = one_preparation(&host);
        assert_eq!(row.preparation.body, b"captured bytes");
        assert_eq!(row.state, PreparationState::Asked);
        assert_eq!(frames(&host), 1);
        let product = Product {
            reply: entry(8, 30),
            produced: vec![entry(9, 20)],
        };
        let attempts = apply(
            &mut host,
            2,
            vec![
                answer(V1, id, Ok(entry(7, 10))),
                prepared(b"stranger", id, 1, Ok(product.clone())),
                prepared(V2, id, 0, Ok(product)),
            ],
        )
        .await;
        assert_eq!(refusal(&attempts.submissions[0]).reason, reason::NOT_FOUND);
        assert_eq!(
            refusal(&attempts.submissions[1]).reason,
            reason::UNAUTHORIZED
        );
        assert_eq!(
            refusal(&attempts.submissions[2]).reason,
            reason::INVALID_INPUT
        );
        let failure = Refusal::new(reason::INVALID_INPUT, "worker refused bytes");
        let refused = apply(
            &mut host,
            3,
            vec![prepared(V2, id, 2, Err(failure.clone()))],
        )
        .await;
        applied(&refused.submissions[0]);
        assert_eq!(
            finished(&refused.submissions[0]).answers,
            vec![Err(failure)]
        );
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_preheld_reply_does_not_bypass_the_new_preparation_bundle_custody() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1]).await;
        let reply = entry(8, 30);
        let put = blob::contract::Op::Put {
            blobs: vec![blob::contract::Entry {
                id: reply.id,
                len: reply.len,
                kind: reply.kind.clone(),
            }],
        };
        apply(
            &mut host,
            1,
            vec![signed(SIGNER, "blobs", abi::encode(&put))],
        )
        .await;
        apply(&mut host, 2, vec![receipt(V1, 0)]).await;
        assert!(host.source().holds(&reply.id, TIME + 2).await.unwrap());
        apply(&mut host, 3, vec![prepare(b"new products", 4)]).await;
        let (id, _) = one_preparation(&host);
        let product = Product {
            reply: reply.clone(),
            produced: vec![entry(9, 20)],
        };
        apply(&mut host, 4, vec![prepared(V1, id, 3, Ok(product.clone()))]).await;
        let (_, row) = one_preparation(&host);
        let PreparationState::Putting {
            bundle,
            read,
            produced,
        } = row.state
        else {
            panic!("awaiting custody");
        };
        assert_eq!(produced, product.produced);
        assert_eq!(read.entry, reply);
        assert!(host.source().holds(&reply.id, TIME + 4).await.unwrap());
        let early = apply(&mut host, 5, vec![ready(b"anyone", id)]).await;
        assert_eq!(refusal(&early.submissions[0]).reason, reason::WRONG_STATE);
        assert_eq!(frames(&host), 1);
        apply(&mut host, 6, vec![receipt(V1, bundle)]).await;
        let resumed = apply(&mut host, 7, vec![ready(b"after custody", id)]).await;
        applied(&resumed.submissions[0]);
        assert_eq!(
            finished(&resumed.submissions[0]).answers,
            vec![Ok(abi::encode(&read))]
        );
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn preparation_refuses_zero_chunks_and_waits_for_its_answer_however_many_blocks_pass() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1]).await;
        let invalid = apply(&mut host, 1, vec![prepare(b"bytes", 0)]).await;
        let nested = find(&invalid.submissions[0], reads::PROGRAM);
        assert_eq!(refusal(nested[0]).reason, reason::INVALID_INPUT);
        apply(&mut host, 2, vec![prepare(b"captured", 3)]).await;
        let (id, _) = one_preparation(&host);
        let long_past = 2 + 2 * reads::WAIT;
        for height in 3..long_past {
            apply(&mut host, height, Vec::new()).await;
        }
        assert_eq!(one_preparation(&host).0, id);
        let failed = Refusal::new(reason::CORRUPT, "the validator failed");
        let answers = vec![prepared(V1, id, 2, Err(failed.clone()))];
        let block = apply(&mut host, long_past, answers).await;
        assert_eq!(finished(&block.submissions[0]).answers, vec![Err(failed)]);
        assert_eq!(frames(&host), 0);
        assert!(host.source().preparations().unwrap().is_empty());
    });
}

#[test]
fn a_product_whose_bytes_nobody_holds_is_given_again_until_the_validators_hold_one() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1, V2]).await;
        apply(&mut host, 1, vec![prepare(b"captured bytes", 4)]).await;
        let (id, _) = one_preparation(&host);
        let product = Product {
            reply: entry(8, 30),
            produced: vec![entry(9, 20)],
        };
        apply(&mut host, 2, vec![prepared(V1, id, 1, Ok(product.clone()))]).await;
        let again = apply(&mut host, 3, vec![prepared(V2, id, 2, Ok(product.clone()))]).await;
        applied(&again.submissions[0]);
        let PreparationState::Putting { bundle, read, .. } = one_preparation(&host).1.state else {
            panic!("awaiting custody");
        };
        assert_eq!((bundle, read.at), (1, 2));
        let held = vec![receipt(V1, 1), receipt(V2, 1)];
        apply(&mut host, 4, held).await;
        let late = apply(&mut host, 5, vec![prepared(V1, id, 2, Ok(product))]).await;
        assert_eq!(refusal(&late.submissions[0]).reason, reason::WRONG_STATE);
        let resumed = apply(&mut host, 6, vec![ready(b"anyone", id)]).await;
        let done = finished(&resumed.submissions[0]);
        assert_eq!(done.answers, vec![Ok(abi::encode(&read))]);
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_preparation_stays_in_custody_for_its_caller_and_one_given_again_does_not() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1]).await;
        let chunk = |seed| Entry {
            kind: "chunk".into(),
            ..entry(seed, 20)
        };
        let product = |reply, produced| Product {
            reply: chunk(reply),
            produced: vec![chunk(produced)],
        };
        apply(&mut host, 1, vec![prepare(b"first", 4)]).await;
        let (id, _) = one_preparation(&host);
        apply(&mut host, 2, vec![prepared(V1, id, 1, Ok(product(1, 2)))]).await;
        apply(&mut host, 3, vec![receipt(V1, 0)]).await;
        apply(&mut host, 4, vec![ready(b"anyone", id)]).await;
        assert_eq!(in_custody(&host, [1, 2]).await, [true, true]);
        assert!(rostered(&host, &chunk(1).id), "the caller holds the reply");

        apply(&mut host, 5, vec![prepare(b"second", 4)]).await;
        let (id, _) = one_preparation(&host);
        apply(&mut host, 6, vec![prepared(V1, id, 5, Ok(product(3, 4)))]).await;
        apply(&mut host, 7, vec![prepared(V1, id, 6, Ok(product(5, 6)))]).await;
        let arrived = apply(&mut host, 8, vec![receipt(V1, 1), receipt(V1, 2)]).await;
        assert_eq!(refusal(&arrived.submissions[0]).reason, reason::NOT_FOUND);
        applied(&arrived.submissions[1]);
        assert_eq!(in_custody(&host, [3, 4]).await, [false, false]);
        assert_eq!(in_custody(&host, [5, 6]).await, [true, true]);
        assert_eq!(in_custody(&host, [1, 2]).await, [true, true]);
    });
}

fn chunks(numbered: std::ops::Range<u64>) -> Vec<Entry> {
    let chunk = |n: u64| {
        let mut digest = [0u8; 32];
        digest[..8].copy_from_slice(&n.to_be_bytes());
        Entry {
            id: BlobId::Sha256(digest),
            ..entry(0, 1)
        }
    };
    numbered.map(chunk).collect()
}

#[test]
fn an_answer_given_again_has_a_frame_as_whole_as_the_first() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            fuel: Limits::LEAST.fuel,
            ..Limits::default()
        };
        let founding = genesis_with(&[V1], limits);
        let founded = Host::found(context, "net", dir.path(), block_id(0), founding);
        let (mut host, _) = founded.await.unwrap();
        apply(&mut host, 1, vec![prepare(b"captured bytes", 1)]).await;
        let (id, _) = one_preparation(&host);
        let a_frame_records = limits.fuel / runtime::price::ROW_WRITTEN;
        let more_than_half = a_frame_records / 2 + 1;
        for (height, bundle) in [(2, 0), (3, 1)] {
            let first = height * a_frame_records;
            let product = Product {
                reply: entry(8, 30),
                produced: chunks(first..first + more_than_half),
            };
            let answers = vec![prepared(V1, id, 1, Ok(product.clone()))];
            applied(&apply(&mut host, height, answers).await.submissions[0]);
            let put = PreparationState::Putting {
                bundle,
                read: Read {
                    entry: product.reply,
                    at: 1,
                },
                produced: product.produced,
            };
            assert!(one_preparation(&host).1.state == put, "bundle {bundle}");
        }
        let arrived = apply(&mut host, 4, vec![receipt(V1, 0), receipt(V1, 1)]).await;
        assert_eq!(refusal(&arrived.submissions[0]).reason, reason::NOT_FOUND);
        applied(&arrived.submissions[1]);
    });
}

#[test]
fn an_answer_whose_chunks_spend_the_frame_that_records_them_still_reaches_who_waits() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            fuel: Limits::LEAST.fuel,
            ..Limits::default()
        };
        let founding = genesis_with(&[V1], limits);
        let founded = Host::found(context, "net", dir.path(), block_id(0), founding);
        let (mut host, _) = founded.await.unwrap();
        apply(&mut host, 1, vec![prepare(b"captured bytes", 1)]).await;
        let (id, _) = one_preparation(&host);
        let more_than_a_frame_records = limits.fuel / runtime::price::ROW_WRITTEN + 1;
        let product = Product {
            reply: entry(8, 30),
            produced: chunks(0..more_than_a_frame_records),
        };
        let answering = apply(&mut host, 2, vec![prepared(V1, id, 1, Ok(product))]).await;
        let answering = &answering.submissions[0];
        applied(answering);
        let spent = refusal(find(answering, "blobs")[0]).clone();
        assert_eq!(spent.reason, reason::TRAP);
        assert_eq!(finished(answering).answers, vec![Err(spent)]);
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_preparation_whose_caller_is_gone_leaves_nothing_in_custody() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1]).await;
        apply(&mut host, 1, vec![prepare(b"bytes", 4)]).await;
        let (id, _) = one_preparation(&host);
        let product = Product {
            reply: entry(8, 30),
            produced: vec![Entry {
                kind: "chunk".into(),
                ..entry(9, 20)
            }],
        };
        apply(&mut host, 2, vec![prepared(V1, id, 1, Ok(product))]).await;
        let another_code = Change::Set(programs::Entry {
            program: "awaiter".into(),
            code: host.programs().unwrap()["blobs"],
            params: Vec::new(),
        });
        let swap = signed(SIGNER, "programs", abi::encode(&another_code));
        apply(&mut host, 3, vec![swap]).await;
        apply(&mut host, 4, vec![receipt(V1, 0)]).await;
        assert_eq!(frames(&host), 0);
        assert_eq!(in_custody(&host, [8, 9]).await, [true, true]);
        let ended = apply(&mut host, 5, vec![ready(b"anyone", id)]).await;
        applied(&ended.submissions[0]);
        assert_eq!(in_custody(&host, [8, 9]).await, [false, false]);
    });
}
