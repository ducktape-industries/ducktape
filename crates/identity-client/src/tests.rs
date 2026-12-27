use std::cell::Cell;

use abi::kernel::identity::Consent;
use borsh_json::Interface;
use device_code::{Answer, Asked, Asking, Fault, Standing};
use futures::{StreamExt as _, stream};
use keyscheme::KeyScheme;
use serde_json::json;

use crate::{shapes, watched};

fn identity() -> Interface {
    let of = borsh::schema::BorshSchemaContainer::for_type::<borsh::schema::BorshSchemaContainer>();
    let written = serde_json::from_str(include_str!("identity.schema")).unwrap();
    let section = borsh_json::encode(&of, of.declaration(), "schema", &written).unwrap();
    Interface::read(&section).unwrap()
}

#[tokio::test]
async fn a_wait_looks_at_once_and_at_each_block_until_it_finds() {
    let heads = stream::iter([Ok(7), Ok(8), Ok(9)]).chain(stream::pending());
    let looks = Cell::new(0);
    let look = async || {
        looks.set(looks.get() + 1);
        Ok((looks.get() > 3).then_some(40))
    };
    assert_eq!(watched(heads, look).await, Ok(40));
    assert_eq!(looks.get(), 4, "once at first, and once a block");
}

#[tokio::test]
async fn a_wait_ends_with_its_connection_and_says_so() {
    let nothing = async || Ok(None::<()>);
    let ended = watched(stream::empty::<Result<u64, _>>(), nothing).await;
    assert!(matches!(ended, Err(Fault::Failed(why)) if why.contains("closed the connection")));
}

#[test]
fn identity_takes_what_a_key_says_and_answers_what_it_reads() {
    let identity = identity();
    let consent = Consent {
        key: vec![1, 2],
        account: 17,
        expires_at: u64::MAX,
        proof: vec![3],
    };
    let answer = Answer {
        hello: vec![1],
        sealed: vec![2],
    };
    for scheme in [KeyScheme::Ed25519, KeyScheme::MlDsa65] {
        for op in [
            shapes::add_key("git", scheme, &consent),
            shapes::ask_to_join(scheme, &[4]),
        ] {
            let encoded = identity.encode_op(&op).unwrap();
            assert_eq!(identity.decode_op(&encoded).unwrap(), op);
        }
    }
    for op in [
        shapes::remove_key(17, &[1]),
        shapes::stop_asking(5),
        shapes::answer_asking(5, &answer),
    ] {
        identity.encode_op(&op).unwrap();
    }
    for query in [
        shapes::of_key(&[1]),
        shapes::generation(&[1]),
        shapes::profile(17),
        shapes::asking(5),
        shapes::asking_answer(5, 0),
    ] {
        identity.encode_query(&query).unwrap();
    }
    let standing = json!({
        "request": 5, "key": "03", "scheme": "ml_dsa65", "hello": "04", "answered": 1, "takes": 1024,
    });
    for reply in [
        json!({ "number": null }),
        json!({ "number": 17 }),
        json!({ "generation": 2 }),
        json!({ "asking": null }),
        json!({ "asking": standing }),
        json!({ "asking_answers": [{ "hello": "01", "sealed": "02" }] }),
    ] {
        let bytes = borsh_json::encode(&identity.schema, &identity.reply, "reply", &reply).unwrap();
        assert_eq!(identity.decode_reply(&bytes).unwrap(), reply);
    }
    let asks = Asking {
        request: 5,
        key: vec![3],
        scheme: abi::Scheme::MlDsa65,
        hello: vec![4],
        answered: 1,
        takes: 1024,
    };
    assert_eq!(shapes::standing(&standing), Standing::Asks(asks));
    let taken = json!({ "hello": "01", "sealed": "02" });
    assert_eq!(shapes::answer(&taken), Some(answer));

    let ask = shapes::ask_to_join(KeyScheme::MlDsa65, &[4]);
    let ask = identity.encode_op(&ask).unwrap();
    let returned = identity.returned("identity", &ask, &abi::encode(&(98305u64, 1u64)));
    let asked = Asked {
        request: 98305,
        place: 1,
    };
    assert_eq!(shapes::asked(&returned["returned"]), Some(asked));
}

#[test]
fn a_place_holds_nothing_a_request_or_one_of_a_kind_this_build_does_not_read() {
    assert_eq!(shapes::standing(&json!(null)), Standing::Nothing);
    let later = json!({
        "request": 5, "key": "03", "scheme": "a_later_one", "hello": "04", "answered": 0, "takes": 8,
    });
    assert_eq!(shapes::standing(&later), Standing::Unread);
    assert_eq!(shapes::answer(&json!({ "hello": "01" })), None);
}
