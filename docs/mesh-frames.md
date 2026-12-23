# What members write to each other

Every message between two members of a network's mesh is one frame of the vendored
`commonware-p2p` lookup wire, and its first byte is its kind. A node that reads a kind it has no
name for ends the link, so this list is a contract between every build that runs.

| First byte | Frame | Written by |
| --- | --- | --- |
| 0 | data: channel, message | upstream |
| 1 | ping | upstream |
| 2, and 4 to 207 | upstream's, as it adds them | |
| 3 | a credit from a build before 208 was taken: read and passed over, written by none | this patch |
| 208 | stated data: channel, token, message | this patch |
| 209 | credit: channel, amount | this patch |
| 210 | refused: channel, token | this patch |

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
