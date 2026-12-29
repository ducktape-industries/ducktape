# ducklink

The `duck://` link: one grammar for naming a thing on a ducktape network, read in one place.

```text
duck://<label>-<salt>/<program>/<tail…>
duck://dognet-b5b6ea90/chat/general/42
duck://dognet-b5b6ea90/@ducktape-industries/chat/general/42
```

**The authority is the chain id.** The workspace registry keys a network `<label>#<salt>` (the
salt being hex digits of the genesis digest: 8 today, any even count from 8 to 64 reads), and `#`
starts a URL fragment, so a link writes the same pair with `-`. The salt is the match key; the
label is display. Whether a label agrees with the registry is the reader's question, not this
crate's: it reads nothing.

**The program comes next, by its id.** A bare id is one segment (`chat`). An `owner/name` id is
two, the first starting with `@` (`@ducktape-industries/chat`); `@` is in no program id, so a
first segment without it is always a bare id, and every link written before owners existed reads
as it did. This crate doesn't know which programs exist (the `programs` program's roster does), so
it checks only the spelling (`abi::is_id`: a name, or an owner and a name, each `1..=64` of
`[a-z0-9_-]`). `Link::program` holds the id itself (`ducktape-industries/chat`), and `Display`
writes it back with its `@`.

**The tail carries any name, in exactly one spelling.** A segment may hold any text but `/`, NUL,
`.` and `..`. `Link::tail` holds it decoded; `Display` writes a byte literally iff it is RFC 3986
unreserved (`A-Z a-z 0-9 - . _ ~`) and every other byte as `%XX` in uppercase hex; `parse` refuses
every other spelling of the same name instead of normalising it. Two spellings of one link would
be two cache keys and two registry lookups. What a tail means is the program's to say, and a view
that names one copies that rule beside itself.

The chain id and the program are lowercase and never encoded, and nothing here case-folds
anything: `A` and `a` in a tail segment are two names. A network's name is its chain's label, so
`network_label(name)` is the one rule for it (one or more of `a-z`, `0-9` and `-`): the parser
reads a label by it, founding and a node's start refuse a name it refuses, and the app checks a
name by it as it is typed. `ChainId::of` answers `None` for any other name.

## A network's own link

```text
duck://tls-65e87242
duck://tls-65e87242#<letters>
```

The chain id alone opens a network: whoever is on it goes in, and whoever holds a link to a page or a
room of it has the same id in that. It finds the network at an introducer and proves nothing, since
anyone makes another network with the same eight digits. `NetworkLink` reads and writes it, in any
case.

**What stands after the `#` is one thing, `Brings`**, for a device that was never there. It says whom
the link lets in (`Lets`: whoever holds an invitation's secret, or another device of whoever shows it),
and by what the device tells the network from a look-alike: the rest of the first block's digest, and
what the validators its maker knew go by (`light::SetDigest`). And it says who leads there: the
introducers that find the network, or, where none does, computers of the network with the addresses each
has on its own networks (`Computer`), which lead there only from a device on one of them. It names no
address a computer has on the internet, since a link is passed on. One that names neither was made for the
introducers its reader asks anyway, as a bare link is. It is borsh in the letters `letters` writes, and grows as
`docs/growing-shapes.md` says: a field at the end is passed over by an earlier reader, and a kind of
`Lets` it has no name for asks for an update.

- `Link::parse` and `Display` round-trip; `Link::new` builds one from its parts by the same rules.
- `mint(chain, program, tail)`: a link from a session's chain id text; `minter(chain, program)`
  mints many on one chain and program, reading the chain once.
- `path(program, tail)` and `on_chain(chain, path)`: a path on the reader's own chain, for a
  program, which can't name its chain (`@o/forge/programs/213`).
- `tail(path)`, `number(segment)`: a tail read alone, and a segment's one spelling of a number.
- `letters`: bytes in the letters A to Z and the digits 2 to 7, which a QR code writes short.
- `bare_end(run)`: the length of a link typed in prose, less the sentence's punctuation.

## Repository overview

the `duck://` link: `duck://<chain>/<program>/<tail…>`, one spelling per name, no
program names known here
