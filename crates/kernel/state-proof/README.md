# state-proof

The bytes a network's state is committed in, and the checks a reader makes of
them. Every node, linked network and client computes these alike, so they are
ducktape's own and stay as they are whatever commonware's own formats do.

- `Op` is an operation of a program's log, in the bytes its leaf hashes.
- `tree::Tree` gives the root of that log its form.
- `holds` answers whether a proof shows a write at a location under a root. It
  does not show the write is the key's last, nor prove a key absent.
- `roots` is the settled root over every program's root and log size, and opens
  only the programs a reader asks for.

`state` commits with it, `light` and the crosspond program check with it.
