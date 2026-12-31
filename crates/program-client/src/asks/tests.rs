use borsh::BorshSchema;

use super::*;

#[derive(BorshSchema)]
#[allow(dead_code)]
enum Op {
    TakeOut {
        node: Vec<u8>,
    },
    RegisterInvited {
        name: String,
        invite: Vec<u8>,
        proof: Vec<u8>,
    },
}

#[derive(BorshSchema)]
#[allow(dead_code)]
enum Query {
    Beside { key: Vec<u8> },
}

#[derive(BorshSchema)]
#[allow(dead_code)]
enum Reply {
    Pair(Option<Vec<u8>>),
}

#[derive(BorshSchema)]
#[allow(dead_code)]
struct Speaks {
    op: Op,
    query: Query,
    reply: Reply,
}

#[test]
fn a_program_is_held_to_taking_an_ask_and_to_what_is_read_of_the_answer() {
    let section = abi::encode(&borsh::schema_container_of::<Speaks>());
    let program = Interface::read(&section).unwrap();
    let asks = halo::all();
    let met = asks.iter().map(|ask| match ask.taken_by(&program) {
        Ok(()) => (ask.name(), "met"),
        Err(Unmet::Untaken(_)) => (ask.name(), "untaken"),
        Err(Unmet::Unread(_)) => (ask.name(), "unread"),
    });
    assert_eq!(
        met.collect::<Vec<_>>(),
        [
            ("beside", "unread"),
            ("beside", "untaken"),
            ("take_out", "met"),
            ("leave", "untaken"),
            ("lacks", "untaken"),
            ("lends", "untaken"),
            ("register_invited", "met"),
            ("log_read", "untaken"),
        ]
    );
    let mut needed = asks.iter().filter(|ask| ask.without == Without::Fails);
    assert!(needed.all(|ask| ask.taken_by(&program).is_ok()));
}
