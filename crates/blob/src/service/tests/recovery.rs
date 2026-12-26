use super::*;
use crate::service::Missed;

#[test]
fn a_member_that_resets_leaves_the_source_to_say_a_blob_is_unheld() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let id = id_of(abi::HashKind::Sha256, &frame("part", b"reset").unwrap()).unwrap();
        let source = Unserving {
            moves: watch::Sender::default(),
            asked: std::sync::Mutex::default(),
        };
        let reset = async {
            let inbound = lane.accept().await.unwrap();
            assert_eq!(inbound.class, Class::Critical);
            drop(inbound);
        };
        let mut fetching = service.fetch_or(id, Class::Critical, Some(&source));
        let (fetched, ()) = tokio::join!(fetching.next(), reset);
        assert_eq!(
            fetched,
            super::super::Fetched::Unheld,
            "a member that never answers holds back no unheld the source declares"
        );
        assert_eq!(*source.asked.lock().unwrap(), vec![id]);
    });
}

#[test]
fn an_explicit_lacks_after_a_reset_does_not_erase_the_failed_answer() {
    runtime::Runner::default().start(|context| async move {
        let (reset, reset_seat) = member(&context.child("reset"), 1);
        let (lacking, lacking_seat) = member(&context.child("lacking"), 2);
        let (asker, asker_seat) = member(&context.child("asker"), 3);
        for halo in [&reset, &lacking, &asker] {
            halo.seat(vec![
                reset_seat.clone(),
                lacking_seat.clone(),
                asker_seat.clone(),
            ]);
        }
        let reset_lane = reset
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let lacking_lane = lacking
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let id = id_of(
            abi::HashKind::Sha256,
            &frame("part", b"reset then lacks").unwrap(),
        )
        .unwrap();
        service.inner.state().senders.insert(
            id,
            super::super::SentBy {
                key: reset_seat.key.clone(),
                carried_until: 0,
            },
        );
        let served = async {
            drop(reset_lane.accept().await.unwrap());
            let inbound = lacking_lane.accept().await.unwrap();
            assert_eq!(
                answer(&store, inbound).await,
                Err(TransferFailure::Unserved)
            );
        };
        let (round, ()) = tokio::join!(service.inner.round(&id, None, Class::Critical), served);
        let unreached = match round {
            Err(super::super::Missed::Unanswered(unreached)) => unreached,
            other => panic!("a member that reset may still hold the blob: {other:?}"),
        };
        assert_eq!(
            unreached.into_keys().collect::<Vec<_>>(),
            vec![reset_seat.key]
        );
    });
}

#[test]
fn a_member_that_serves_no_blobs_is_asked_again_as_the_network_goes_on_only_where_it_votes() {
    runtime::Runner::default().start(|context| async move {
        let (serves_none, seat) = member(&context.child("serves_none"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker.clone(),
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let id = id_of(abi::HashKind::Sha256, &frame("part", b"nowhere").unwrap()).unwrap();
        let mut rounds = Vec::new();
        for validator in [false, true] {
            let seat = Seat {
                validator,
                ..seat.clone()
            };
            for halo in [&serves_none, &asker] {
                halo.seat(vec![seat.clone(), asker_seat.clone()]);
            }
            rounds.push(service.inner.round(&id, None, Class::Critical).await);
        }
        let [
            Err(Missed::Unreached(rests)),
            Err(Missed::Unanswered(starts)),
        ] = &rounds[..]
        else {
            panic!(
                "a halo rests until its link changes, a validator is still starting: {rounds:?}"
            );
        };
        assert!(
            [rests, starts]
                .iter()
                .all(|asked| asked.contains_key(&seat.key))
        );
    });
}
