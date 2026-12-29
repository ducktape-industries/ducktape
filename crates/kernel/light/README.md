# light

A light client of a ducktape network. A reader trusts one epoch's validator
set (`Trust`: the network's name, its epoch length, the epoch and the keys).
`Trust::accept` takes a later `Header`: a block of an epoch at or after the
trusted one that settles a height from the close before that epoch up to the
block (the epoch's opening block settles that close itself), with its simplex
finalization, the roots that block settles and the validator set
`$network` records, with that record's proof, and answers the moved trust and
the accepted roots, or refuses: a header before the trusted epoch, one signed by
a third or less of the trusted set (`Unlinked`: the reader first accepts the
headers of the set changes between, which a node keeps and answers at
`/v1/prove/changes`, else trusts a later set anew; `Walk` takes a trust over
them to a node's newest provable block, and says what to ask for next),
and anything that does not check (`Forged`). `Accepted::verify` checks each
written row a node proves under one program's accepted root. `Trust::links`
answers that same more-than-a-third rule from a certificate and its set alone,
without the block or proofs, so a node can tell whether a change it keeps links
to the set before.

`Header::block` holds the bytes the certificate finalizes the digest of. That is
the block whole, or, from the first epoch that opens after a block has run under
`Version::Headed`, the block's heading, laid out as a block whose frames are
lines: first a record of the height `prove::RESERVED` with the root of the
block's own frames, last the settled record. A network founded with that version
has headings from height 1. `Trust::accept` reads both one way
and needs to know neither the version nor the form. A heading holds no byte of the
block's frames; a header of a block from before keeps the block whole for good, as
the certificate is of nothing shorter.

A later version may put more lines between those two, and a client that does not
know one passes over it. That is safe only while each of these holds:

- No line changes or qualifies what a client that passes over it has checked: the
  height, the time, the settled root, the epoch, its validators, how many signed.
  A version that has to change one changes the record's own mark
  (`prove::SETTLED`), so that such a client refuses the header.
- Only a reader of proofs passes over a line. A node that votes for a block or
  takes one makes the heading from the block itself.
- Whoever reads a line besides the settled record first sees that the first line
  is the body's root. No validator votes for a block that carries a record of the
  height `prove::RESERVED` among its frames (`Opening::admits`), so what begins
  with one is a heading. Any other line may look like a frame of a block that is
  whole.

The proofs are `state-proof`'s: a proven row shows that write is in the log at
that close. They do not show it is the key's last write, nor prove a key
absent. A node answers `/v1/prove` (`Prove` in, `Proved` out, borsh), from the
newest close it holds with the block that settled it. `Accepted` names that
block's height beside the settled one, and `tip` names the block itself, as a
frame signed over it does.
