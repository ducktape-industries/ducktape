// What identity answers as JSON, as its live interface spells it.

use device_code::{Answer, Asked, Asking, Standing};
use keyscheme::KeyScheme;
use serde::Deserialize as _;
use serde_json::Value;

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
