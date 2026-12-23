// Source lint: no outcome of these modules is decided by time passing. Each waits on the event
// itself: a word from its peer, the connection's end, a block, or the node going away.

const EVENT_DRIVEN: [&str; 9] = [
    "relay.rs",
    "pool.rs",
    "live/mod.rs",
    "live/table.rs",
    "live/tracks.rs",
    "live/lane.rs",
    "live/groups.rs",
    "live/grants.rs",
    "live/said.rs",
];

const CLOCKS: [&str; 6] = [
    "sleep(",
    "sleep_until(",
    "::timeout(",
    "::timeout_at(",
    "::interval(",
    "Instant::now",
];

#[test]
fn no_event_driven_module_reads_a_clock() {
    let reading: Vec<(&str, &str)> = EVENT_DRIVEN
        .iter()
        .flat_map(|module| {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join(module);
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            let code = text
                .split("mod tests {")
                .next()
                .unwrap_or_default()
                .to_owned();
            CLOCKS
                .iter()
                .filter(move |clock| code.contains(**clock))
                .map(move |clock| (*module, *clock))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        reading.is_empty(),
        "modules that wait on a clock: {reading:?}"
    );
}
