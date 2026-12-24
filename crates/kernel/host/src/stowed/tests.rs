use std::num::NonZeroU32;

use abi::HashKind;

use super::*;

fn id() -> BlobId {
    blob::id_of(HashKind::Sha256, b"chunk 1\0a").unwrap()
}

fn body() -> Body {
    Body {
        kind: "chunk".into(),
        len: 1,
        since: 7,
    }
}

fn roster(held: Vec<(&str, Held)>) -> Vec<u8> {
    let held = held.into_iter().map(|(holder, held)| (holder.into(), held));
    abi::encode(&held.collect::<Holders>())
}

#[test]
fn a_kind_s_row_is_no_blob_s_and_lies_past_every_roster() {
    let key = kind("files", "chunk");
    let reads = reader("harness");
    assert!(names_no_blob(&reads) && reads.as_slice() > LINES);
    assert_eq!(reads_at(&reads).unwrap(), "harness");
    assert!(names_no_blob(&key));
    assert!(key.starts_with(&kinds("files")));
    assert!(!key.starts_with(&kinds("file")));
    assert!(key.as_slice() > LINES);
    assert!(!names_no_blob(&namespace::blob(&id())));
    assert!(!namespace::is_index(&key));
}

#[test]
fn a_roster_s_word_is_unread_only_where_every_holder_s_is() {
    let unread = Held::Unread {
        alone: false,
        lines: 2,
        body: body(),
    };
    let on_a_line = Held::Lines {
        alone: false,
        lines: NonZeroU32::MIN,
    };
    let uploaded = Held::Uploaded(body());
    let holding = |held| {
        let stowed = told(Some(&roster(held))).unwrap();
        stowed.map(|stowed| (stowed.holding, stowed.since))
    };
    assert_eq!(told(None).unwrap(), None);
    assert_eq!(told(Some(b"")).unwrap(), None, "holders no roster names");
    assert_eq!(holding(vec![("chat", on_a_line.clone())]), None);
    assert_eq!(
        holding(vec![("chat", unread.clone()), ("files", unread.clone())]),
        Some((HeldAs::Unread, 7))
    );
    assert_eq!(
        holding(vec![("chat", on_a_line), ("files", unread.clone())]),
        Some((HeldAs::Read, 7))
    );
    assert_eq!(
        holding(vec![("blobs", uploaded.clone())]),
        Some((HeldAs::Uploaded, 7))
    );
    assert_eq!(
        holding(vec![("blobs", uploaded), ("files", unread)]),
        Some((HeldAs::Unread, 7))
    );
}

#[test]
fn a_page_of_rosters_goes_on_right_past_the_last_blob_and_names_no_index_row() {
    let page = rosters(Some(&id()), 64);
    let last = namespace::blob(&id());
    assert!(page.lo > last);
    assert!(page.lo < [&last[..], &[1]].concat());
    assert_eq!(page.hi.as_deref(), Some(LINES));
    assert_eq!(page.limit, Some(64));
    assert!(rosters(None, 64).lo.is_empty());
}
