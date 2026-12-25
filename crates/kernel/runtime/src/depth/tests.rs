//! What names a rewriting, beside the file that is part of the name so that a test renames none.
use super::{Bulk, MANIFEST, REWRITERS, named, releases, rewriting};

#[test]
fn the_manifest_a_rewriting_is_named_by_pins_each_release_that_rewrites_a_code() {
    let releases = releases(MANIFEST);
    assert_eq!(releases.len(), REWRITERS.len());
    for release in releases {
        assert!(release.contains("\"="), "{release}");
    }
}

#[test]
fn what_rewrites_a_code_differently_has_a_name_of_its_own() {
    let names = [None, Some(Bulk::Free), Some(Bulk::Charged)].map(rewriting);
    assert_ne!(names[0], names[1]);
    assert_ne!(names[1], names[2]);
    assert_ne!(names[0], names[2]);
}

#[test]
fn only_a_release_that_rewrites_a_code_renames_the_rewriting() {
    let with_another = format!("{MANIFEST}\n[target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n");
    for bulk in [Bulk::Free, Bulk::Charged].map(Some) {
        assert_eq!(named(&with_another, bulk), rewriting(bulk));
        for release in releases(MANIFEST) {
            let newer = MANIFEST.replace(release, &release.replace("\"=", "\"=1"));
            assert_ne!(named(&newer, bulk), rewriting(bulk), "{release}");
        }
    }
}
