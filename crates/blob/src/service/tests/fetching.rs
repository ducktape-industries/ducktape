use super::*;
use crate::service::Fetched;

struct Pair {
    holder: Arc<Halo>,
    service: Service,
    store: Blobs,
    _dirs: [tempfile::TempDir; 2],
}

fn pair(context: &runtime::Context) -> Pair {
    let (holder, holder_seat) = member(&context.child("holder"), 1);
    let (asker, asker_seat) = member(&context.child("asker"), 2);
    for halo in [&holder, &asker] {
        halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
    }
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let service = Service::start(
        asker,
        Blobs::open(dirs[0].path()).unwrap(),
        Vec::new(),
        Config::default(),
    )
    .unwrap();
    Pair {
        holder,
        service,
        store: Blobs::open(dirs[1].path()).unwrap(),
        _dirs: dirs,
    }
}

fn blob(body: &[u8]) -> (abi::BlobId, Vec<u8>) {
    let framed = frame("part", body).unwrap();
    (id_of(abi::HashKind::Sha256, &framed).unwrap(), framed)
}

#[test]
fn a_fetch_no_member_could_be_asked_for_goes_on_once_the_member_serves_the_lane() {
    runtime::Runner::default().start(|context| async move {
        let Pair {
            holder,
            service,
            store,
            _dirs,
        } = pair(&context);
        let (id, framed) = blob(b"served later");
        store.write(&id, &framed).unwrap();
        let other = Lane {
            name: "ducktape/other".to_owned(),
            id: 9,
            ..blobs_lane()
        };
        holder.plane().lanes(vec![other.clone()]);
        let mut fetching = service.fetch(id, Class::Critical);
        assert_eq!(fetching.next().await, Fetched::Unheld);
        let serving = Service::start(holder.clone(), store, Vec::new(), Config::default()).unwrap();
        holder.plane().lanes(vec![blobs_lane(), other]);
        fetching.landed().await;
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
        drop(serving);
    });
}

#[test]
fn a_fetch_every_member_lacks_ends_once_the_blob_lands_on_another_path() {
    runtime::Runner::default().start(|context| async move {
        let Pair {
            holder,
            service,
            store,
            _dirs,
        } = pair(&context);
        let serving = Service::start(holder, store, Vec::new(), Config::default()).unwrap();
        let (id, framed) = blob(b"written here");
        let mut fetching = service.fetch(id, Class::Critical);
        assert_eq!(fetching.next().await, Fetched::Unheld);
        let landing = async {
            service.store().write(&id, &framed).unwrap();
        };
        tokio::join!(fetching.landed(), landing);
        drop(serving);
    });
}

#[test]
fn a_fetch_asked_again_takes_the_blob_a_member_gained_since_it_lacked_it() {
    runtime::Runner::default().start(|context| async move {
        let Pair {
            holder,
            service,
            store,
            _dirs,
        } = pair(&context);
        let (id, framed) = blob(b"gained since");
        let serving = Service::start(holder, store, Vec::new(), Config::default()).unwrap();
        let mut fetching = service.fetch(id, Class::Critical);
        assert_eq!(fetching.next().await, Fetched::Unheld);
        serving.store().write(&id, &framed).unwrap();
        assert_eq!(fetching.again().await, Fetched::Landed);
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
    });
}
