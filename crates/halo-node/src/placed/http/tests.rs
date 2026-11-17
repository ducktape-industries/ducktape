use super::*;

#[test]
fn only_routed_public_addresses_are_public() {
    let closed = [
        "127.0.0.1",
        "10.1.2.3",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "240.0.0.1",
        "::1",
        "fc00::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "::",
    ];
    for ip in closed {
        assert!(!public(ip.parse().unwrap()), "{ip} is not public");
    }
    for ip in ["8.8.8.8", "1.1.1.1", "2001:4860:4860::8888"] {
        assert!(public(ip.parse().unwrap()), "{ip} is public");
    }
}

#[test]
fn a_private_literal_is_refused_before_anything_is_sent() {
    for target in [
        "http://127.0.0.1:8200/v1/secret",
        "http://[::1]/",
        "https://10.0.0.5/",
    ] {
        let refusal = public_url(target).unwrap_err();
        assert_eq!(refusal.reason, reason::INVALID_INPUT, "{target}");
    }
    assert!(public_url("https://api.example.com/v1").is_ok());
}

#[test]
fn a_name_with_no_public_address_does_not_resolve() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let resolved = runtime.block_on(PublicOnly.resolve("localhost".parse().unwrap()));
    let error = resolved
        .err()
        .expect("localhost has only loopback addresses");
    assert_eq!(error.to_string(), "localhost has no public address");
}

#[derive(Debug, thiserror::Error)]
#[error("error sending request for url (https://api.example.com/v1)")]
struct Sending(#[source] Closed);

#[derive(Debug, thiserror::Error)]
#[error("connection closed before message completed")]
struct Closed;

#[test]
fn a_refusal_keeps_every_cause_of_the_error_that_made_it() {
    let refusal = refused(&Sending(Closed));
    let told = "error sending request for url (https://api.example.com/v1): connection closed before message completed";
    assert_eq!(
        (refusal.reason.as_str(), refusal.sentence.as_str()),
        (reason::WRONG_STATE, told)
    );
}

fn held(
    streams: &Streams,
    stream: u64,
) -> futures::channel::mpsc::UnboundedSender<std::io::Result<bytes::Bytes>> {
    let (send, chunks) = futures::channel::mpsc::unbounded();
    let body = reqwest::Body::wrap_stream(chunks);
    let response = reqwest::Response::from(axum::http::Response::new(body));
    streams
        .held()
        .insert(stream, Arc::new(tokio::sync::Mutex::new(response)));
    send
}

#[tokio::test]
async fn a_stream_waiting_for_its_next_chunk_holds_up_no_other_stream() {
    let streams = Streams::default();
    let _quiet = held(&streams, 0);
    let talking = held(&streams, 1);
    talking
        .unbounded_send(Ok(bytes::Bytes::from_static(b"hi")))
        .unwrap();
    let (quiet, talked) = (abi::encode(&0u64), abi::encode(&1u64));
    let waiting = next_chunk(&quiet, &streams);
    futures::pin_mut!(waiting);
    let answered = tokio::select! {
        _ = &mut waiting => unreachable!("stream 0 has no chunk yet"),
        answered = next_chunk(&talked, &streams) => answered.unwrap(),
    };
    assert_eq!(answered, abi::encode(&Some(b"hi".to_vec())));
}
