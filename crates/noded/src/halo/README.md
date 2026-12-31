# halo

The member's end of the `ducktape/halo` lane. A halo node reaches the network only over halo,
through a member, and an app that reached this node through a coordinator speaks to it only over
halo; this module is what the node serves them.

Each halo stream is one HTTP connection to the route table the node's own door serves
(`server::api`), so the lane grants nothing the door does not grant anyone at the node's address:

- writes are frames their signers signed (submit), and blob puts are what any door takes;
- blob holds are signed by the halo node's key and admitted as on the door (`retain::admit_hold`),
  for a node the halo role places a slot on;
- admin verbs carry the node's own signature, and so do consent asks;
- every read is judged by the one judge the door asks (`readers.rs`), under what the lists of
  `server::api` say each route reads, so a halo node or an app reads with a read pass as any other
  reader does; `prove` and the kept validator-set changes (`/v1/prove/changes`, and
  `/v1/kept/changes` for a node that lacks them) answer with proofs a light client checks;
- the access info (`/v1/access`) is the node's own signed word, the same to every asker.

Three things stand at the node's HTTP address and not here; `server::router` adds them for itself.
The relay and seen routes need a socket address. The HTTP doors of its halo's lanes
(`/v1/lane/<lane>/http/...`) are for a plain HTTP client, which cannot dial halo, so a link shows no
stranger a door the node's owner gave no address for. A path neither serves answers 404 naming it
(`server::unrouted`). The lane's router is `server::halo_lane_router`.

Which keys hold a link to open a stream on is halo's, as `docs/reference.md` says: the admission gate
decides whom a coordinator's introduction reveals this node to, and once founded the node takes a
link from a key that already knows its address as it takes any unseated key's. What such a link has the
node hold is bounded like any connection's (`docs/reference.md`, "Connections hold no more than the computer
has left"), and a request over it counts for the link itself.

A browser that an introducer brought (`browsers.rs`; `docs/reference.md`, "A page of a network at home, in a
browser") is served the same router, each data channel it opens one HTTP connection, and is judged as
whoever comes over a link an introducer carried.

## Why the crate is spelled `::halo` here

The networking crate that carries the lane is also named `halo` (`crates/networking/halo`). Inside
noded this module shadows it at the crate root, so noded names the crate `::halo` where the two
would meet: in `lib.rs` and in this module. The lane's own constants and wire live in the crate
`halo-lane` (`::halo_lane`).
