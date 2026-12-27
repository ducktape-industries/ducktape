# What members write to each other

Every message between two members of a network's mesh is one frame of the vendored
`commonware-p2p` lookup wire, and its first byte is its kind. A node that reads a kind it has no
name for ends the link, so this list is a contract between every build that runs.

| First byte | Frame | Written by |
| --- | --- | --- |
| 0 | data: channel, message | upstream |
| 1 | ping | upstream |
| 2, and 4 to 207 | upstream's, as it adds them | |
| 3 | a credit from a build before 208 was taken: read and passed over, written by none | `stated-delivery` |
| 208 | stated data: channel, token, message | `stated-delivery` |
| 209 | credit: channel, amount | `stated-delivery` |
| 210 | refused: channel, token | `stated-delivery` |

- A number is given once. A frame of ours that changes takes the next number after ours, never
  another meaning for one of these.
- A node writes a frame of ours only to a peer whose member record declares it reads it
  (`noded` `speaks.rs`). `stated-frames` declares 208 to 210; a new frame is declared by a new
  name. `stated` declared the same three as 2, 3 and 4: a node that declares only that is
  written none of them.
- A record can outlive the code that wrote it: a node put back on a build from before keeps the
  record until its own declaration lands, and that build ends a link on the first frame of ours.
  So a member whose link ends with none of these heard from it is written none until the records
  are read again, at the next epoch. Its links hold meanwhile, and the block that corrects its
  record reaches everyone.
- 3 goes back to upstream once no member runs a build that writes it, which is before the
  vendored crate is moved to a version that gives it a meaning.

## Stated delivery

A plain message to a member can be lost with nobody told, so whoever needs an answer asks again
after a while, whether it was lost or only slow. A stated message is told its fate, so it is
asked again when it was lost and at no other time. `crates/networking/stated-delivery` owns the
frames above, the credit of a link and a requester's book. The vendored `commonware-p2p` and
`commonware-resolver` only call it, and `vendor/README.md` lists where.

A channel states what happens to its messages when it is registered with
`lookup::Network::register_stated`. `send_stated` then answers a token for one message to one
member, and `recv_stated` on the same channel hears, beside the messages, what became of each
token:

| Fate | What it says |
| --- | --- |
| queued | the message is on the link it names, in its turn. It reaches the member unless that link ends |
| refused | the message is not with the member: no link carried it, the member has no reader for it or its reader no room for what it says (a relayed frame, `noded::relay`), or this node's network closed |
| ended | the link it names is gone, and with it whatever was queued there and not answered |
| credited | the member gave room for so many more messages on the link it names |

- **Credit.** A link states a channel from the first credit the member gives for it until the
  link ends, and until then `send_stated` answers `NotStated` and the plain send stands. Each side
  gives one burst of the channel's quota when the link opens, and one more message for each its
  reader takes. So a message is dropped by neither end once it is read off the link. A member that
  writes past the credit it was given, or leaves more than a burst waiting for credit it does not
  give, has its link ended.
- **A fetch.** The resolver asks the members whose link states its channel first. That request has
  no deadline. It is asked again at once when it was refused or its link ended, and after the
  usual pause when the member has no reader for it. A request over a link that does not state the
  channel keeps the published crate's deadline.
- **A channel only newer builds have.** Credit for a channel a node did not register is read and
  passed over, and it gives none for it. So `Sender::states` alone tells a build that has the
  channel from one that does not, and a new stated channel needs no new declared name.
- **Channels that are not stated.** They are sent and received as the published crate does it. So
  is everything on its discovery network and its simulated one.

## A block as the list of its frames

Channel 6 (`consensus::channel::LISTS`) is stated, and carries what two members say of a block one
of them proposed. The block's maker writes a list to each of the epoch's validators whose link
states the channel, and those write back to it alone. What a member says there that has no seat in
the two newest epochs is passed over. `consensus` `proposals/message.rs` owns the bytes, whose first
is the message's kind:

| First byte | Message | Says |
| --- | --- | --- |
| 0 | list: round, id, head, parts | the block with this id, proposed in this round. The head is the block written with no frames. Each part is one frame: 0, its sha256 and its length, or 1 and its bytes, for one the maker wrote itself |
| 1 | ask: id, places | the reader of that list lacks the frames at these places, each named once and in order |
| 2 | answer: id, frames | those frames, or none where the maker holds the block no more or the places are none of its |

- A frame's name is the sha256 of all its bytes. A submission's id leaves its signature out, and
  the block's id does not.
- A list is held to the length a block may have before anything is asked for, and a frame that is
  not as long as the list says ends the list.
- A reader takes the whole of a message or none of it, and passes over one it does not read. So a
  message never gains a field: one that says more is a new kind, takes the next number and is
  written only to a member that is known to read it.
- A list says nothing of what consensus proposed. A validator hands followers the block of a round
  when its own engine names it and the round's leader listed it, once a round.
- A maker answers for a block it listed, and for no other it holds.
- A list that turns out wrong is dropped and its sender is not blocked: it costs the round what a
  leader that sends nothing costs it.
- An ask that was refused or whose link ended is asked again over the next link. One that was
  answered, or that the maker has no reader for, is not.
