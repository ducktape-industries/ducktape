// Source lint: the writer announces a height (its view, its tip, its change stream) only after
// the block is kept in history, and a record that fails returns before any announcement.

fn applied() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/run.rs");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let start = text
        .find("async fn applied<E: Context>(")
        .expect("run.rs holds the writer's apply step");
    let body = &text[start..];
    let end = body.find("\n}\n").expect("the apply step ends");
    body[..end].to_owned()
}

const ANNOUNCEMENTS: [&str; 3] = [
    "publish(daemon, state_view)",
    "daemon.tips.send_replace(block.height)",
    "daemon.publish(",
];

const RECORDS: [&str; 2] = [".record(", ".record_unrecorded("];

#[test]
fn every_height_the_writer_announces_is_kept_in_history_first() {
    let body = applied();
    let at = |needle: &str| {
        body.find(needle)
            .unwrap_or_else(|| panic!("the apply step names {needle}"))
    };
    let kept = RECORDS.iter().map(|record| at(record)).max().unwrap();
    for announcement in ANNOUNCEMENTS {
        assert!(
            at(announcement) > kept,
            "{announcement} comes before the block is kept"
        );
    }
}

#[test]
fn a_record_that_fails_announces_nothing() {
    let body = applied();
    for record in RECORDS {
        let call = &body[body.find(record).unwrap()..];
        let statement = &call[..call.find(';').unwrap()];
        assert!(
            statement.trim_end().ends_with('?'),
            "{record} returns its failure before any announcement"
        );
    }
}
