use super::*;
use crate::service::{TransferCounts, Transfers};

#[test]
fn actual_service_fetch_and_serve_count_once_and_cache_hits_do_not_transfer() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("part", b"measured").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        store.write(&id, &framed).unwrap();
        let server = Service::start(holder, store, Vec::new(), Config::default()).unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let client = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        assert_eq!(client.transfers(), Transfers::default());
        client.fetch(id, Class::Client).landed().await;
        server.inner.transfers.serving_idle().await;
        let done = TransferCounts {
            started: 1,
            completed: 1,
            ..TransferCounts::default()
        };
        assert_eq!(client.transfers().fetching, done);
        assert_eq!(server.transfers().serving, done);
        assert_eq!(client.store().framed(&id).unwrap(), Some(framed));
        client.fetch(id, Class::Critical).landed().await;
        assert_eq!(client.transfers().fetching, done);
        assert_eq!(server.transfers().serving, done);
    });
}

#[test]
fn protocol_lacks_and_local_open_failure_have_distinct_outcomes() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let server = Service::start(
            holder,
            Blobs::open(held.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let client = Service::start(
            asker.clone(),
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let id = id_of(abi::HashKind::Sha256, &frame("part", b"absent").unwrap()).unwrap();
        assert!(
            client
                .inner
                .pull(&holder_seat.key, &id, None, Class::Client)
                .await
                .is_err()
        );
        server.inner.transfers.serving_idle().await;
        let lacked = TransferCounts {
            started: 1,
            unserved: 1,
            ..TransferCounts::default()
        };
        assert_eq!(client.transfers().fetching, lacked);
        assert_eq!(server.transfers().serving, lacked);
        asker.plane().lanes(Vec::new());
        assert!(
            client
                .inner
                .pull(&holder_seat.key, &id, None, Class::Client)
                .await
                .is_err()
        );
        assert_eq!(
            client.transfers().fetching,
            TransferCounts {
                started: 2,
                unserved: 1,
                failed: 1,
                ..TransferCounts::default()
            }
        );
        assert_eq!(server.transfers().serving, lacked);
    });
}

#[test]
fn dropped_joiner_and_critical_supersession_follow_the_actual_attempts() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("part", b"superseded").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        store.write(&id, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let client = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let parked = {
            let joining = client.fetch(id, Class::Client).landed();
            tokio::select! {
                () = joining => panic!("the member has not answered"),
                inbound = lane.accept() => inbound.unwrap(),
            }
        };
        assert_eq!(client.transfers().fetching.in_flight, 1);
        let served = async {
            let inbound = lane.accept().await.unwrap();
            assert_eq!(inbound.class, Class::Critical);
            answer(&store, inbound).await.unwrap();
        };
        tokio::join!(client.fetch(id, Class::Critical).landed(), served);
        client.inner.transfers.fetching_idle().await;
        assert_eq!(
            client.transfers().fetching,
            TransferCounts {
                started: 2,
                completed: 1,
                superseded: 1,
                ..TransferCounts::default()
            }
        );
        drop(parked);
    });
}
