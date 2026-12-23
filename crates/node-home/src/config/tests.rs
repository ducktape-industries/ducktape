use super::{Settings, coordinators};

const TAKEN: &str = include_str!("taken.toml");

fn keys_of(table: &str) -> Vec<String> {
    let refused = Settings::parse(&format!("{table}no_such_key = 1\n")).unwrap_err();
    let (_, keys) = refused.split_once(", expected ").unwrap();
    let keys = keys.split('`').skip(1).step_by(2);
    keys.map(str::to_owned).collect()
}

#[test]
fn a_node_toml_a_published_stable_took_is_read() {
    let light = Settings::parse(TAKEN).unwrap().light.unwrap();
    assert_eq!((light.epoch, light.verify), (7, true));
}

#[test]
fn every_key_this_build_takes_is_written_where_no_key_is_taken_out() {
    let taken: toml::Table = toml::from_str(TAKEN).unwrap();
    let mut unwritten = Vec::new();
    let mut tables = vec![(String::new(), &taken)];
    while let Some((at, table)) = tables.pop() {
        for key in keys_of(&at) {
            match table.get(&key) {
                Some(toml::Value::Table(inner)) => tables.push((format!("[{key}]\n"), inner)),
                Some(_) => {}
                None => unwritten.push(format!("{at}{key}")),
            }
        }
    }
    assert!(unwritten.is_empty(), "taken.toml lacks {unwritten:?}");
}

#[test]
fn a_key_no_stable_took_is_refused_beside_one_no_longer_read() {
    let refused = Settings::parse("[light]\nsources = []\nverfy = true\n").unwrap_err();
    assert!(
        refused.starts_with("line 3: unknown field `verfy`"),
        "{refused}"
    );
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
    assert!(coordinators("sequence = 1\nseq = 2\n").is_err());
}
