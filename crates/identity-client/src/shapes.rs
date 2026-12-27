// identity's ops, queries and answers as JSON, each as its live interface spells it.

use abi::kernel::identity::Consent;
use device_code::{Answer, Asked, Asking, Standing};
use keyscheme::KeyScheme;
use serde::Deserialize as _;
use serde_json::{Value, json};

pub(crate) fn of_key(key: &[u8]) -> Value {
    json!({ "of_key": { "key": abi::hex(key) } })
}

pub(crate) fn generation(key: &[u8]) -> Value {
    json!({ "generation": { "key": abi::hex(key) } })
}

pub(crate) fn profile(account: u64) -> Value {
    json!({ "profile": { "number": account } })
}

pub(crate) fn asking(place: u64) -> Value {
    json!({ "asking": { "place": place } })
}

pub(crate) fn asking_answer(request: u64, nth: u32) -> Value {
    json!({ "asking_answers": { "request": request, "from": nth, "limit": 1 } })
}

pub(crate) fn ask_to_join(scheme: KeyScheme, hello: &[u8]) -> Value {
    json!({ "ask_to_join": { "scheme": scheme, "hello": abi::hex(hello) } })
}

pub(crate) fn answer_asking(request: u64, answer: &Answer) -> Value {
    json!({ "answer_asking": {
        "request": request,
        "hello": abi::hex(&answer.hello),
        "sealed": abi::hex(&answer.sealed),
    }})
}

pub(crate) fn stop_asking(request: u64) -> Value {
    json!({ "stop_asking": { "request": request } })
}

pub(crate) fn add_key(label: &str, scheme: KeyScheme, consent: &Consent) -> Value {
    json!({ "add_key": {
        "scheme": scheme,
        "label": label,
        "consent": {
            "key": abi::hex(&consent.key),
            "account": consent.account,
            "expires_at": consent.expires_at,
            "proof": abi::hex(&consent.proof),
        },
    }})
}

pub(crate) fn remove_key(account: u64, key: &[u8]) -> Value {
    json!({ "remove_key": { "account": account, "key": abi::hex(key) } })
}

pub(crate) fn asked(returned: &Value) -> Option<Asked> {
    Some(Asked {
        request: returned["request"].as_u64()?,
        place: returned["place"].as_u64()?,
    })
}

pub(crate) fn standing(said: &Value) -> Standing {
    match said {
        Value::Null => Standing::Nothing,
        said => read(said).map_or(Standing::Unread, Standing::Asks),
    }
}

fn read(asking: &Value) -> Option<Asking> {
    Some(Asking {
        request: asking["request"].as_u64()?,
        key: bytes(&asking["key"])?,
        scheme: KeyScheme::deserialize(&asking["scheme"]).ok()?.scheme(),
        hello: bytes(&asking["hello"])?,
        answered: count(&asking["answered"])?,
        takes: count(&asking["takes"])?,
    })
}

pub(crate) fn answer(said: &Value) -> Option<Answer> {
    Some(Answer {
        hello: bytes(&said["hello"])?,
        sealed: bytes(&said["sealed"])?,
    })
}

fn bytes(hex: &Value) -> Option<Vec<u8>> {
    hex::decode(hex.as_str()?).ok()
}

fn count(number: &Value) -> Option<u32> {
    number.as_u64()?.try_into().ok()
}
