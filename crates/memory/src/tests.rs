use super::*;

#[test]
fn a_process_says_what_it_uses_and_can_take_no_more_than_nobody_has() {
    let mut memory = Memory::default();
    let whole = memory.whole().unwrap();
    assert!(memory.used().unwrap() < whole);
    assert!(memory.left().unwrap() < whole);
}
