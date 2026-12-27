# borsh-json

any program's values as JSON, by the borsh schema its code carries (`ducktape.schema`):
`encode` (JSON to the bytes the type's own `BorshSerialize` writes), `decode` (bytes to
the one JSON form `encode` reads back), `shape` (each type as JSON a model follows) and
`variant` (an enum's variant by its tag). An op asked as a query, and a query sent as an op, is
refused as what it is (`Fault::OtherSide`). An agent's `network_*` tools are its words (`discover`);
an op whose declared return is abi's `HttpResponse` reads as its status, headers and body. Bytes that
read as nothing more answer `unread` (why), `len` and `sha256`, never the bytes themselves, so a
reader's context holds no dump of them.

A program is a stranger's, and so are its types and its bytes: `decode`, `encode`, `shape`,
`example` and `declared_at` all stop at `MAX_DEPTH` values held in one another with
`Fault::Deep`, so no reply or schema can use up its reader's stack. Nor its memory: a list of
what takes no bytes, whose count alone would say how long it is, is refused.

A program names a thousand types and a value is made of a few, so an `Interface` holds its section's
bytes and reads a type where a value first reaches it (`Schema`, one of abi's `Types`, as a whole
`BorshSchemaContainer` is). What is wrong in a type is told by who reaches it: one the schema does not
define or that does not read is `Fault::Undefined`, one borsh has no form for `Fault::Unsupported`. A
whole schema is judged once, where it is written (`tools::sections_of`).

What says nothing need not be written: `encode` takes an object without a field that is an option, a
`Later` field, or a struct of nothing but such fields (a page request with no cursor and no limit),
that struct as `null`, and a variant holding it by its bare name. It writes the bytes of `null` or
`{}` there, and nothing for a `Later` field; a field or a variant's value that has to be written is
refused by name.

A shape that may grow (`abi::open`, `docs/growing-shapes.md`) reads as what it holds, and what this
schema has no name for is kept, so every value still writes back to its own bytes:

| In the schema | As JSON |
| --- | --- |
| `Open<T>` | the `T`; `{"$value": T, "$later": hex}` where bytes follow it; `{"$unread": hex}` where it is of a kind the schema lacks, or holds values past `MAX_DEPTH` |
| a `Later` field | the field, left out where its writer did not send it, and then every one after it too |
| a word of an enum that has `Other` | its name; `{"other": byte}` for one named since |
