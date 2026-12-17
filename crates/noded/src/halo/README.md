# halo

The member's end of the `ducktape/halo` lane. A halo node reaches the network only over halo,
through a member, and this module is what that member serves it.

It accepts only four calls, each halo stream one HTTP connection to the same handlers the node's
own routes run:

- **submit**: a frame to land, and the watch that tells it landed;
- **blob put**: a blob, whole or in parts;
- **blob hold**: the blobs released past a height its placed reads name, kept at this member until
  the hold lapses. The hold is signed by the halo node's key and admitted as on the member's own
  route (`retain::admit_hold`), for a node the halo role places a slot on;
- **verified read**: status, capabilities, query, scan, pinned scan (`/v1/scan/pinned`), head and
  close pins (`/v1/pin`, `/v1/pin/close`), prove, pinned prove (`/v1/prove/pinned`), the kept
  validator-set changes (`/v1/prove/changes`), heads, blob
  get, blobs, catalog pages, block, block facts, tx, txs, the changes and watch sockets, and the session socket
  (`/v1/session`), whose asks the lane's own routes answer. Proof is per route: `prove` answers with a proof the halo node's light client checks,
  and a caller that needs a read proven asks for it there. The other reads answer as the member
  serves them over its own API, and blob get, blobs, catalog pages, block, block facts, tx, txs, the pins, prove and pinned prove are
  judged by the same read lists there (`server::judged_blobs`, `server::judged_chain`), so a halo node reads them with a
  read pass as any other reader does.

A placement reads the serving member's release offers through this lane. `POST /v1/catalog`
uses the same handler and blob read pass as the member's own API. `/v1/catalog/put` stays off
this lane. A page describes that member's release channel, not consensus state.

Every other path answers 404, naming what the lane serves. The allowlist is
`server::halo_lane_router`.

## Why the crate is spelled `::halo` here

The networking crate that carries the lane is also named `halo` (`crates/networking/halo`). Inside
noded this module shadows it at the crate root, so noded names the crate `::halo` where the two
would meet: in `lib.rs` and in this module. The lane's own constants and wire live in the crate
`halo-lane` (`::halo_lane`).
