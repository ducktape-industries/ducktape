use super::*;

pub(crate) fn carried(schema: &str) -> borsh_json::Interface {
    let of = borsh::schema::BorshSchemaContainer::for_type::<borsh::schema::BorshSchemaContainer>();
    let written = serde_json::from_str(schema).unwrap();
    let section = borsh_json::encode(&of, of.declaration(), "schema", &written).unwrap();
    borsh_json::Interface::read(&section).unwrap()
}

#[derive(Debug)]
struct Layer {
    text: &'static str,
    cause: Option<Box<Layer>>,
}

impl std::fmt::Display for Layer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.text)
    }
}

impl std::error::Error for Layer {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause.as_deref().map(|cause| cause as _)
    }
}

fn links(texts: &[&'static str]) -> Layer {
    let (last, rest) = texts.split_last().expect("one text at least");
    rest.iter().rev().fold(
        Layer {
            text: last,
            cause: None,
        },
        |cause, text| Layer {
            text,
            cause: Some(Box::new(cause)),
        },
    )
}

#[test]
fn an_error_prints_every_cause_under_it() {
    let error = links(&[
        "error sending request for url (https://node.example/v1/status)",
        "client error (Connect)",
        "tcp connect error",
        "Connection refused (os error 111)",
    ]);
    assert_eq!(
        with_causes(&error),
        "error sending request for url (https://node.example/v1/status): client error (Connect): tcp connect error: Connection refused (os error 111)"
    );
}

#[test]
fn a_cause_the_error_above_already_printed_is_not_printed_twice() {
    let error = links(&[
        "the founding file does not parse: expected `=`",
        "expected `=`",
        "at line 3",
    ]);
    assert_eq!(
        with_causes(&error),
        "the founding file does not parse: expected `=`: at line 3"
    );
}

#[test]
fn an_error_with_no_cause_prints_as_itself() {
    assert_eq!(
        with_causes(&links(&["the node closed its change stream"])),
        "the node closed its change stream"
    );
}
