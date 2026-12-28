use super::{
    ArtifactSettings, ConsensusSettings, LightSettings, LoadSettings, Settings, coordinators,
};

const TAKEN: &str = include_str!("taken.toml");

#[test]
fn a_node_toml_a_published_stable_took_is_read_but_for_what_no_build_reads_now() {
    let read = Settings::parse(TAKEN).unwrap();
    let light = read.light.unwrap();
    assert_eq!((light.epoch, light.verify), (7, true));
    assert_eq!(
        read.unread,
        [
            "load.live_lane_backlog",
            "load.halo_lane_backlog",
            "load.state_lane_backlog",
            "light.sources"
        ]
    );
}

#[test]
fn every_key_this_build_takes_is_written_where_no_key_is_taken_out() {
    let Settings {
        listen: Some(_),
        http: Some(_),
        tls: Some(_),
        halo: Some(_),
        own_halo: Some(_),
        router_port: Some(_),
        follow_core: Some(_),
        halo_owner: Some(_),
        live: Some(_),
        picked,
        log: Some(_),
        block_cpus: Some(_),
        load:
            LoadSettings {
                halo_egress: Some(_),
                halo_inbound_streams: Some(_),
                halo_datagrams: Some(_),
                blob_serves_in_flight: Some(_),
                blob_backlog: Some(_),
                blob_gatherers: Some(_),
                live_session_inbound: Some(_),
                live_session_outbound: Some(_),
                live_group_queue: Some(_),
                live_peer_queue: Some(_),
                live_lane_per_sender: Some(_),
                live_linger_ms: Some(_),
                asks_at_once: Some(_),
                query_fuel: Some(_),
                proven_closes: Some(_),
            },
        consensus:
            ConsensusSettings {
                leader_timeout_ms: Some(_),
                certification_timeout_ms: Some(_),
                timeout_retry_ms: Some(_),
            },
        light:
            Some(LightSettings {
                network: _,
                epoch_length: _,
                epoch: _,
                validators: _,
                verify: true,
            }),
        artifact: ArtifactSettings {
            origin: Some(_),
            pages,
        },
        unread: _,
    } = Settings::parse(TAKEN).unwrap()
    else {
        panic!("taken.toml lacks a key this build takes");
    };
    assert!(!pages.is_empty() && !picked.is_empty());
}

#[test]
fn a_workspace_lists_its_coordinators_by_hex_key_and_address_with_their_sequence() {
    let key = "07".repeat(32);
    let text =
        format!("sequence = 2\n\n[[list]]\nkey = \"{key}\"\nat = \"coordinator.example:9100\"\n");
    let listed = coordinators(&text).unwrap();
    assert_eq!(listed.sequence, 2);
    assert_eq!(listed.list.len(), 1);
    assert_eq!(listed.list[0].key, vec![7; 32]);
    assert_eq!(listed.list[0].at, "coordinator.example:9100");
    assert_eq!(
        coordinators("").unwrap(),
        abi::role::halo::Coordinators::default()
    );
    assert!(coordinators("[[list]]\nkey = \"zz\"\nat = \"x:1\"\n").is_err());
    assert_eq!(coordinators("sequence = 1\nseq = 2\n").unwrap().sequence, 1);
}

#[test]
fn a_setting_this_build_does_not_have_is_named_and_the_rest_reads() {
    let text = "log = \"debug\"\nretired = 1\n[load]\negress_lane_backlog = 64\nblob_backlog = 9\n";
    let read = Settings::parse(text).unwrap();
    assert_eq!(read.log.as_deref(), Some("debug"));
    assert_eq!(read.load.blob_backlog.unwrap().get(), 9);
    assert_eq!(read.unread, ["retired", "load.egress_lane_backlog"]);
    let refused = Settings::parse("\nhttp = \"nowhere\"\n").unwrap_err();
    assert!(refused.starts_with("line 2: "), "{refused}");
}
