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
fn a_pass_is_read_of_its_header_a_sockets_protocols_and_an_earlier_apps_url() {
    let request = |uri: &str, header: Option<(&str, &str)>| {
        let mut request = axum::http::Request::builder().uri(uri);
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        carried(&request.body(()).unwrap().into_parts().0)
    };
    assert_eq!(request("/v1/blocks", None), None);
    let headed = request("/v1/blocks", Some((READ_HEADER, "ab")));
    assert_eq!(headed.as_deref(), Some("ab"));
    let offered = crate::wire::socket_protocols("cd").join(", ");
    let socket = request(
        "/v1/watch/chat?keys",
        Some(("sec-websocket-protocol", &offered)),
    );
    assert_eq!(socket.as_deref(), Some("cd"));
    let bare = request(
        "/v1/watch/chat?keys",
        Some(("sec-websocket-protocol", crate::wire::SOCKET_PROTOCOL)),
    );
    assert_eq!(bare, None);
    let earlier = request("/v1/watch/chat?keys&read=ef", None);
    assert_eq!(earlier.as_deref(), Some("ef"));
    let both = request("/v1/watch/chat?read=ef", Some((READ_HEADER, "ab")));
    assert_eq!(both.as_deref(), Some("ab"));
    assert_eq!(request("/v1/watch/chat?spread=ef", None), None);
}

#[test]
fn a_pass_not_in_hex_or_not_signed_under_the_read_namespace_is_refused() {
    let passed = |carried: &str, network: &[u8]| {
        let frame = framed(carried)?;
        node::verify_read(&frame, network)
    };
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
