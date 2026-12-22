use commonware_cryptography::Signer as _;
use node::Signing as _;

use super::*;

fn listed(unread: &[&str], account: Option<u64>, member: bool) -> Judged {
    let readable = Readable {
        account,
        unread: unread.iter().map(|name| (*name).to_owned()).collect(),
    };
    Judged::Listed { readable, member }
}

fn admits(judged: &Judged, read: Read<'_>) -> bool {
    judged.admitted(&read).is_ok()
}

#[test]
fn with_no_name_listed_every_read_is_admitted() {
    let open = Judged::Open;
    assert!(admits(&open, Read::Program("compute")));
    assert!(admits(&open, Read::Chain));
    assert!(admits(&open, Read::Blob));
    assert!(open.unread().is_empty());
}

#[test]
fn a_reader_reads_every_program_but_the_listed_ones_it_is_not_admitted_to() {
    let designer = listed(&["compute", "explorer"], Some(30), false);
    assert!(admits(&designer, Read::Program("chat")));
    assert!(!admits(&designer, Read::Program("compute")));
    let refusal = designer.admitted(&Read::Program("explorer")).unwrap_err();
    assert_eq!(refusal.reason, reason::UNAUTHORIZED);
    assert_eq!(designer.unread(), ["compute", "explorer"]);
}

#[test]
fn the_chain_is_read_by_a_member_or_by_a_reader_every_list_admits() {
    assert!(!admits(&listed(&["compute"], Some(30), false), Read::Chain));
    assert!(admits(&listed(&[], Some(17), false), Read::Chain));
    assert!(admits(&listed(&["compute"], None, true), Read::Chain));
}

#[test]
fn blobs_are_read_by_a_member_or_by_a_reader_that_holds_an_account() {
    assert!(admits(&listed(&["compute"], Some(30), false), Read::Blob));
    assert!(!admits(&listed(&["compute"], None, false), Read::Blob));
    assert!(admits(&listed(&["compute"], None, true), Read::Blob));
}

#[test]
fn a_pass_rides_in_its_header_or_its_query_parameter() {
    let request = |uri: &str, header: Option<&str>| {
        let mut request = axum::http::Request::builder().uri(uri);
        if let Some(header) = header {
            request = request.header(READ_HEADER, header);
        }
        request.body(()).unwrap().into_parts().0
    };
    let none = request("/v1/blocks", None);
    assert_eq!(carried(&none), None);
    let headed = request("/v1/blocks", Some("ab"));
    assert_eq!(carried(&headed).as_deref(), Some("ab"));
    let socket = request("/v1/watch/chat?keys&read=cd", None);
    assert_eq!(carried(&socket).as_deref(), Some("cd"));
}

#[test]
fn a_pass_not_in_hex_or_not_signed_under_the_read_namespace_is_refused() {
    let unreadable = passed("zz", b"net").unwrap_err();
    assert_eq!(unreadable.reason, reason::INVALID_INPUT);
    let key = commonware_cryptography::ed25519::PrivateKey::from_seed(7);
    let anchor = abi::chain::Tip {
        height: 1,
        id: [0; 32],
    };
    let read = node::Frame::sign_read(&key, b"net", anchor);
    let signer = passed(&hex::encode(read.encode()), b"net").unwrap().signer;
    assert_eq!(signer, read.body.signer);
    let query = node::Frame::sign_query(&key, b"net", anchor, "", Vec::new());
    assert!(passed(&hex::encode(query.encode()), b"net").is_err());
    assert!(passed(&hex::encode(read.encode()), b"elsewhere").is_err());
}
