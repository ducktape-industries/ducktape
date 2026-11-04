# light

A light client of a ducktape network. A reader trusts one epoch's validator
set (`Trust`: the network's name, its epoch length, the epoch and the keys).
`Trust::accept` takes a later `Header`: a block of an epoch at or after the
trusted one that settles a height from the close before that epoch up to the
block (the epoch's opening block settles that close itself), with its simplex
finalization, the roots that block settles and the validator set
`$network` records, with that record's proof, and answers the moved trust and
the accepted roots, or refuses: a header before the trusted epoch, one signed by
a third or less of the trusted set (`Unlinked`: a node keeps no close but its
newest, so the reader trusts a later set anew),
and anything that does not check (`Forged`). `Accepted::verify` checks each
written row a node proves under one program's accepted root.

The proofs are QMDB op proofs: a proven row shows that write is in the log at
that close. They do not show it is the key's last write, nor prove a key
absent. A node answers `/v1/prove` (`Prove` in, `Proved` out, borsh), from the
newest close it holds with the block that settled it. `Accepted` names that
block's height beside the settled one.
