//! The halo's own HTTP address as the base another process on its computer dials, and the folders
//! its halo-node.toml opens to confined runs.
use std::path::PathBuf;

use crate::{opened, reachable_base};

#[test]
fn the_folders_a_halo_opens_to_confined_runs_are_the_absolute_paths_its_file_names() {
    let folder = "/private/var/folders/ab/cdef".to_owned();
    assert_eq!(opened(&[]).unwrap(), Vec::<PathBuf>::new());
    assert_eq!(opened(&[folder.clone()]).unwrap(), [PathBuf::from(&folder)]);
    let refused = opened(&[folder, "Library/Caches".to_owned()]).unwrap_err();
    assert!(refused.to_string().contains("opens Library/Caches"));
}

#[test]
fn an_unspecified_bind_is_dialed_on_loopback_and_a_named_one_as_bound() {
    let base = |bound: &str| reachable_base(bound.parse().unwrap());
    assert_eq!(base("0.0.0.0:38879"), "http://127.0.0.1:38879");
    assert_eq!(base("127.0.0.1:38901"), "http://127.0.0.1:38901");
    assert_eq!(base("[::]:9180"), "http://[::1]:9180");
    assert_eq!(base("192.168.75.48:9180"), "http://192.168.75.48:9180");
}
