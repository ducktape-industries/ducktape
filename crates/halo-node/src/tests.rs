//! The halo's own HTTP address as the base another process on its computer dials.
use crate::reachable_base;

#[test]
fn an_unspecified_bind_is_dialed_on_loopback_and_a_named_one_as_bound() {
    let base = |bound: &str| reachable_base(bound.parse().unwrap());
    assert_eq!(base("0.0.0.0:38879"), "http://127.0.0.1:38879");
    assert_eq!(base("127.0.0.1:38901"), "http://127.0.0.1:38901");
    assert_eq!(base("[::]:9180"), "http://[::1]:9180");
    assert_eq!(base("192.168.75.48:9180"), "http://192.168.75.48:9180");
}
