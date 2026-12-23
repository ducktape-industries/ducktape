use super::*;

mod io;

#[test]
fn pages_keep_peer_and_lane_counters_separate() {
    use commonware_cryptography::{Signer as _, ed25519::PrivateKey};
    let log = TrafficLog::default();
    let a = PrivateKey::from_seed(1).public_key();
    let b = PrivateKey::from_seed(2).public_key();
    log.at("blob", &a, || true).bytes_sent(3);
    log.at("blob", &b, || true).bytes_sent(5);
    log.at("egress", &a, || true).bytes_sent(7);
    let first = log.page(None, 1);
    let second = log.page(first.next.as_ref(), 1);
    let third = log.page(second.next.as_ref(), 1);
    let rows = [&first.rows[0], &second.rows[0], &third.rows[0]];
    assert!(rows.windows(2).all(|pair| pair[0].key < pair[1].key));
    assert_eq!(
        rows.iter().map(|row| row.traffic.bytes_sent).sum::<u64>(),
        15
    );
    assert!(
        rows.iter()
            .any(|row| row.key.lane == "blob" && row.key.peer == a && row.traffic.bytes_sent == 3)
    );
    assert!(
        rows.iter()
            .any(|row| row.key.lane == "blob" && row.key.peer == b && row.traffic.bytes_sent == 5)
    );
    assert_eq!(third.total.bytes_sent, 15);
    assert!(third.next.is_none());
}

#[test]
fn a_forgotten_keys_rows_go_and_the_total_keeps_what_they_counted() {
    use commonware_cryptography::{Signer as _, ed25519::PrivateKey};
    let log = TrafficLog::default();
    let gone = PrivateKey::from_seed(1).public_key();
    let kept = PrivateKey::from_seed(2).public_key();
    log.at("blob", &gone, || true).bytes_sent(3);
    log.at("egress", &gone, || true).bytes_sent(7);
    log.at("blob", &kept, || true).bytes_sent(5);
    log.forget(&gone);
    log.at("blob", &gone, || false).bytes_sent(1);
    let page = log.page(None, usize::MAX);
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].key.peer, kept);
    assert_eq!(page.total.bytes_sent, 16);
}
