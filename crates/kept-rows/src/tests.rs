use borsh::schema::BorshSchemaContainer;
use borsh::{BorshSchema, BorshSerialize};

use super::{Count, body_unread, network_as_links_name_it, row_of, schema_of, unread};

#[allow(dead_code)]
#[derive(BorshSerialize, BorshSchema)]
enum Before {
    Account(u64),
    Root,
    Foreign { network: [u8; 32], account: u64 },
}

#[allow(dead_code)]
#[derive(BorshSerialize, BorshSchema)]
enum After {
    Account(u64),
    Root,
}

#[allow(dead_code)]
#[derive(BorshSchema)]
struct ReadsALongerRow<T>(T);

fn after() -> BorshSchemaContainer {
    BorshSchemaContainer::for_type::<After>()
}

#[test]
fn a_longer_table_reads_a_row_written_longer() {
    let schema = BorshSchemaContainer::for_type::<ReadsALongerRow<After>>();
    let declared = row_of(&schema, schema.declaration());
    assert!(declared.longer);
    let mut row = borsh::to_vec(&Before::Account(21)).unwrap();
    row.extend_from_slice(&[1, 2, 3]);
    assert_eq!(unread(&schema, declared, &row), None);
}

#[test]
fn a_table_of_exact_rows_refuses_trailing_bytes() {
    let schema = after();
    let mut row = borsh::to_vec(&Before::Account(21)).unwrap();
    row.push(1);
    assert!(unread(&schema, row_of(&schema, schema.declaration()), &row).is_some());
}

#[test]
fn a_blob_body_reads_inside_its_frame() {
    let schema = after();
    let row = row_of(&schema, schema.declaration());
    let body = borsh::to_vec(&Before::Account(21)).unwrap();
    let framed = blob::frame("transcript", &body).unwrap();
    assert_eq!(body_unread(&schema, row, &framed), None);
    assert!(body_unread(&schema, row, &body).is_some());
}

#[test]
fn a_row_of_a_variant_the_type_still_has_reads() {
    let schema = after();
    let row = borsh::to_vec(&Before::Account(21)).unwrap();
    assert_eq!(
        unread(&schema, row_of(&schema, schema.declaration()), &row),
        None
    );
}

#[test]
fn a_row_of_the_removed_variant_does_not_read() {
    let schema = after();
    let row = borsh::to_vec(&Before::Foreign {
        network: [7; 32],
        account: 20,
    })
    .unwrap();
    assert!(unread(&schema, row_of(&schema, schema.declaration()), &row).is_some());
}

#[test]
fn a_schema_reads_from_its_borsh_bytes() {
    let bytes = borsh::to_vec(&after()).unwrap();
    let schema = schema_of(&bytes).unwrap();
    assert_eq!(schema.declaration(), after().declaration());
}

#[test]
fn a_count_says_each_unread_key() {
    let mut count = Count::named("channel/");
    count.saw(b"a", None);
    count.saw(b"b", Some("variant 2 is no variant".to_owned()));
    assert_eq!(
        count.to_string(),
        "channel/ read 1 unread 1 missing 0\n  unread 62 variant 2 is no variant"
    );
}

#[test]
fn a_report_tells_its_network_from_another_of_the_same_name() {
    let named = |genesis: [u8; 32]| network_as_links_name_it("harbor", &genesis).unwrap();
    assert_eq!(named([0x72; 32]), "harbor-72727272");
    assert_ne!(named([0x72; 32]), named([0x73; 32]));
}
