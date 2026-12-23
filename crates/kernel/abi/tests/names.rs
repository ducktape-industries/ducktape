//! The one spelling a program id and an owner's name have.
use abi::{is_id, is_name};

#[test]
fn a_name_has_one_spelling() {
    assert!(is_name("programs") && is_name("a-b_c9"));
    for name in ["", "a b", "System", "\u{0441}hat", "chat\u{202e}"] {
        assert!(!is_name(name), "{name:?}");
    }
    assert!(is_name(&"x".repeat(64)) && !is_name(&"x".repeat(65)));
}

#[test]
fn an_id_is_a_name_or_an_owner_and_a_name() {
    for id in ["chat", "ducktape-industries/chat", "a/b"] {
        assert!(is_id(id), "{id:?}");
    }
    for id in [
        "", "/", "a/", "/a", "a/b/c", "a//b", "A/b", "a/B", "a@1", "o/a@1",
    ] {
        assert!(!is_id(id), "{id:?}");
    }
    assert!(is_id(&format!("{}/{}", "o".repeat(64), "n".repeat(64))));
    assert!(!is_id(&format!("{}/n", "o".repeat(65))));
}
