# Shapes that grow

A borsh reader takes the whole of what it is given or none of it. So a shape that is read by code
nobody can update together with its writer (an app already installed, another node, another
network, a program Set last month) cannot gain a field or a kind later, unless it was given one of
the forms below before that reader shipped. `abi::open` holds them; every contract of core, the
programs and the app uses these and no other.

| What may be added | The form | What a reader built earlier sees |
| --- | --- | --- |
| A field at the end of a value | `Open<T>`, the field a `Later<F>` | The value without the field |
| A kind, in a value with fields | `Open<Enum>`; a list of them is `Vec<Open<Enum>>` | `None` for that one item, whose bytes it still carries whole |
| A name, in a value that is one word | `words!` | `Other(byte)`, written back as it came |
| A message on a stream | A variant at the end that leads with its request; the wire's one `heard` | `Heard::Later { kind, request }`, which it skips, or answers when the request is not 0 |
| A kind of stream on the live lane | A variant at the end of `LaneMeta`, whose writer takes an `Unheard` or silence for a refusal and says it the earlier way | It lets the stream go |
| An answer that is one value and nothing after it | `open::read` of its bytes | The value without the field |

- **`Open<T>`** is a `u32` length and then the borsh of `T`. Whoever carries it, compares it or
  proves it against the state does so with its bytes, never with a value encoded again: a row a later
  build grew has bytes an earlier build cannot make.
- **What is kept for others to read has a limit in bytes**, beside the shape, and whoever keeps it
  refuses more. What follows the fields a reader knows is not read, so nothing else bounds it, and
  whoever sent it would decide how much every reader of the list takes. `Runs::told` is one.
- **`Later<T>`** is only ever last in an `Open`, or in a row a program keeps for itself alone, after
  every field that came before it: those are the bytes read whole and by themselves. A writer that
  does not send it gives the field's default, so its default is what the shape meant before the
  field existed. A field cut short is not a default: the value does not read.
- **`words!`** keeps the layout of a borsh enum with no fields, so an enum already on a wire becomes
  one without a byte moving. Tag 255 is never given: a schema that names it `Other` says a reader
  keeps the bytes it has no name for, and the programs' schema check reads it so. In what a block
  brings, `Other` has a protocol version of its own in `abi::began`: a network that has not voted it
  refuses the byte as earlier builds do, and a word named after it needs no version.
- **A row that allows something** (a live grant, a slot's grants) may only gain fields that allow more.
  An earlier reader passes over a field it does not know, so a new condition written as one would let in
  whom it was meant to keep out. A condition is written as a value an earlier reader matches to
  nothing.
- **A reader says what it cannot read.** Something it has no name for is one item it can't use, never
  the end of the page, the connection or the slot list around it, and never the same word as "none" or
  "not allowed". Where the one it answers was built before a word could be added and would end on it,
  the reader keeps the word that one knows and says the rest in its own log.

A shape that is already live keeps its bytes. It gains a form above only by a new query, route,
prefix or variant beside it, and the earlier one goes when no reader of it is left.
