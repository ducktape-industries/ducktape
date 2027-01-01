// What a node staged as it stopped: the next start stages it again, so a put it took still lands.

use super::*;

fn started(dir: &std::path::Path, bundles: Vec<(u64, Bundle)>) -> Service {
    let (node, seat) = member(&SimNet::new(), 2);
    node.seat(vec![seat]);
    let store = Blobs::open(dir).unwrap();
    Service::start(node, store, bundles, Config::default()).unwrap()
}

#[test]
fn an_upload_whose_put_landed_as_the_node_stopped_is_held_and_receipted_by_the_next_start() {
    runtime::Runner::default().start(|_| async move {
        let dir = tempfile::tempdir().unwrap();
        let (framed, entries, body) = put_of(&["taken, and not copied in yet"]);
        let before = started(dir.path(), Vec::new());
        before
            .stage(&entries, &mut body.as_slice(), u64::MAX)
            .await
            .unwrap();
        drop(before);
        let landed_last = vec![(1, recorded(1, entries.clone()))];
        let service = started(dir.path(), landed_last);
        assert_eq!(staged_files(&service), 1, "the stop and the start kept it");
        let mut landed = service.landed();
        landed.wait_for(|landed| *landed > 0).await.unwrap();
        let held = service.store().framed(&entries[0].id).unwrap();
        assert_eq!(held.as_ref(), Some(&framed[0]));
        let receipt = Due {
            says: Says::Receipt(1),
            posted: None,
        };
        let owed = service.applied(2, &BTreeMap::new()).unwrap();
        assert_eq!(owed, vec![receipt]);
        service
            .stage(&entries, &mut body.as_slice(), u64::MAX)
            .await
            .unwrap();
        assert_eq!(staged_files(&service), 2, "a new upload has its own file");
    });
}

#[test]
fn a_start_stages_whole_uploads_alone_and_only_until_their_puts_can_land_no_more() {
    runtime::Runner::default().start(|_| async move {
        let (service, _dir) = quiet();
        let (framed, entries, body) = put_of(&["whole, its put not landed", "cut short"]);
        let (whole, cut) = (&entries[0].id, &entries[1].id);
        let staging = |id, upload| service.store().staging(id, 5, upload).unwrap();
        std::fs::write(staging(whole, 3), &framed[0]).unwrap();
        std::fs::write(staging(cut, 4), &framed[1][..framed[1].len() / 2]).unwrap();
        let of_an_earlier_core = format!("{}.0", crate::name_of(whole));
        let of_an_earlier_core = staging(whole, 3).with_file_name(of_an_earlier_core);
        std::fs::write(&of_an_earlier_core, body).unwrap();
        let left = service.store().left_staged().unwrap();
        assert!(!of_an_earlier_core.exists(), "its name says no last block");
        assert_eq!(left.len(), 2);
        service.inner.stage_again(left);
        assert!(staged_as_framed(&service, &framed[..1]));
        assert_eq!(staged_files(&service), 1, "the one cut short is gone");
        let mut unstaged = service.inner.unstaged.at.subscribe();
        service.applied(5, &BTreeMap::new()).unwrap();
        unstaged.wait_for(|height| *height == 5).await.unwrap();
        assert_eq!(staged_files(&service), 0);
    });
}
