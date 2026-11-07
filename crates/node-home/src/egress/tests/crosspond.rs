use super::*;

const DUCKPOND: &str = "725bcad1000000000000000000000000000000000000000000000000000000ff";

fn linked(name: &str, network: &str, halo: &str) -> String {
    format!("[crosspond.{name}]\nnetwork = \"{network}\"\nhalo = \"{halo}\"\n")
}

fn network(text: &str) -> NetworkId {
    NetworkId::try_from(hex::decode(text).unwrap()).unwrap()
}

#[test]
fn a_crosspond_entry_names_the_network_and_where_its_validators_are_reached_and_serves_no_egress() {
    let text = linked("duckpond", DUCKPOND, "10.43.199.205:9100");
    let config = Config::parse(&text, env, unread).unwrap();
    let peer = Peer {
        network: network(DUCKPOND),
        halo: Some("10.43.199.205:9100".into()),
        https: None,
    };
    assert_eq!(config.crosspond["duckpond"], peer);
    assert!(config.served().is_empty());
    let relayed = format!(
        "[crosspond.duckpond]\nnetwork = \"{DUCKPOND}\"\nhttps = \"wss://duckpond.example\"\n"
    );
    let config = Config::parse(&relayed, env, unread).unwrap();
    assert_eq!(
        config.crosspond["duckpond"].https.as_deref(),
        Some("wss://duckpond.example")
    );
    let none = Config::parse("relay = true\n", env, unread).unwrap();
    assert_eq!(none.served(), [RELAY]);
}

#[test]
fn a_network_that_is_no_digest_one_named_twice_or_one_reached_nowhere_is_refused() {
    let short = linked("duckpond", "725bcad1", "10.43.199.205:9100");
    let unhexed = linked("duckpond", &"zz".repeat(32), "10.43.199.205:9100");
    for text in [short, unhexed] {
        let refused = Config::parse(&text, env, unread).unwrap_err();
        assert!(matches!(refused, Refused::Network { .. }), "{refused:?}");
        assert_eq!(refused.reason(), reason::INVALID_INPUT);
    }
    let twice = [
        linked("duckpond", DUCKPOND, "10.43.199.205:9100"),
        linked("pond", DUCKPOND, "10.43.199.206:9100"),
    ]
    .concat();
    let refused = Config::parse(&twice, env, unread).unwrap_err();
    let Refused::Twice { first, second } = &refused else {
        panic!("not refused for the repeated network: {refused:?}");
    };
    assert_eq!((first.as_str(), second.as_str()), ("duckpond", "pond"));
    let nowhere = format!("[crosspond.duckpond]\nnetwork = \"{DUCKPOND}\"\n");
    let refused = Config::parse(&nowhere, env, unread).unwrap_err();
    let Refused::Unaddressed { name } = &refused else {
        panic!("not refused for naming no address: {refused:?}");
    };
    assert_eq!(name, "duckpond");
    let based = format!("[crosspond.duckpond]\nnetwork = \"{DUCKPOND}\"\nbase = \"http://h:1\"\n");
    let refused = Config::parse(&based, env, unread).unwrap_err();
    assert!(matches!(refused, Refused::Unparsed(_)), "{refused:?}");
}
