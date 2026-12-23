# borsh-json

any program's values as JSON, by the borsh schema its code carries (`ducktape.schema`):
`encode` (JSON to the bytes the type's own `BorshSerialize` writes), `decode` (bytes to
the one JSON form `encode` reads back), `shape` (each type as JSON a model follows) and
`variant` (an enum's variant by its tag). An agent's `network_*` tools are
its words (`discover`); an op whose declared return is abi's `HttpResponse` reads as its status, headers and body. Bytes that read as nothing more answer `unread` (why), `len` and `sha256`,
never the bytes themselves, so a reader's context holds no dump of them.

A program is a stranger's, and so are its types and its bytes: `decode`, `encode`, `shape`,
`example` and `declared_at` all stop at `MAX_DEPTH` values held in one another with
`Fault::Deep`, so no reply or schema can use up its reader's stack.

A shape that may grow (`abi::open`, `docs/growing-shapes.md`) reads as what it holds, and what this
schema has no name for is kept, so every value still writes back to its own bytes:

| In the schema | As JSON |
| --- | --- |
| `Open<T>` | the `T`; `{"$value": T, "$later": hex}` where bytes follow it; `{"$unread": hex}` where it is of a kind the schema lacks, or holds values past `MAX_DEPTH` |
| a `Later` field | the field, left out where its writer did not send it, and then every one after it too |
| a word of an enum that has `Other` | its name; `{"other": byte}` for one named since |
