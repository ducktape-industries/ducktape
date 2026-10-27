use super::*;

#[test]
fn observations_are_service_isolated_and_pages_use_exclusive_keys_without_resetting_totals() {
    let traffic = Traffic::default();
    let alpha = traffic.service("alpha");
    let zeta = traffic.service("zeta");
    alpha.add(|counts| &counts.bytes_sent, 3);
    zeta.add(|counts| &counts.bytes_received, 5);
    alpha.start().finish(End::Completed);
    zeta.start().failed();
    drop(zeta.start());
    let page = traffic.read(None, 1);
    assert_eq!(page.rows[0].service, "alpha");
    assert_eq!(page.rows[0].counts.bytes_sent, 3);
    assert_eq!(page.rows[0].counts.bytes_received, 0);
    assert_eq!(page.next.as_deref(), Some("alpha"));
    let next = traffic.read(page.next.as_deref(), 1);
    assert_eq!(next.rows[0].service, "zeta");
    assert_eq!(next.rows[0].counts.bytes_sent, 0);
    assert_eq!(next.rows[0].counts.bytes_received, 5);
    assert_eq!(next.next, None);
    assert_eq!(next.total, page.total);
    assert_eq!(page.total.requests, 3);
    assert_eq!(page.total.completed, 1);
    assert_eq!(page.total.failed, 1);
    assert_eq!(page.total.cancelled, 1);
    assert_eq!(page.total.in_flight, 0);
    assert!(traffic.read(Some("zz"), 1).rows.is_empty());
    let zero = traffic.read(None, 0);
    assert_eq!(zero.total, page.total);
    assert!(zero.rows.is_empty());
    assert_eq!(zero.next, None);
}

#[tokio::test]
async fn outgoing_bytes_are_charged_only_for_polled_frames_without_losing_size_hints() {
    use bytes::Bytes;
    use http_body::Body as _;
    use http_body_util::BodyExt as _;

    let traffic = Traffic::default();
    let counters = traffic.service("service");
    let attempt = counters.start();
    let mut body = attempt.body(Bytes::from_static(b"payload"));
    assert_eq!(body.size_hint().exact(), Some(7));
    assert_eq!(traffic.read(None, 1).total.bytes_sent, 0);
    let frame = body.frame().await.unwrap().unwrap();
    assert_eq!(frame.into_data().unwrap(), Bytes::from_static(b"payload"));
    assert_eq!(traffic.read(None, 1).total.bytes_sent, 7);
    assert!(body.frame().await.is_none());
    assert_eq!(traffic.read(None, 1).total.bytes_sent, 7);
    assert_eq!(traffic.read(None, 1).total.in_flight, 1);
    attempt.finish(End::Completed);
    let unfinished = counters.start();
    let unpolled = unfinished.body(Bytes::from_static(b"not sent"));
    drop(unpolled);
    drop(unfinished);
    let counts = traffic.read(None, 1).total;
    assert_eq!(counts.bytes_sent, 7);
    assert_eq!(counts.in_flight, 0);
    assert_eq!(counts.completed, 1);
    assert_eq!(counts.cancelled, 1);
}
