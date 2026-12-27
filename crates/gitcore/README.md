# gitcore

git as a library over one `Objects` trait: objects, packs (read, delta, write), walks,
diffs, three-way tree and text merges, and the server side of the wire
(receive-pack verification, a pack taken whole or a run at a time, upload-pack). A program that
holds repositories links it into its wasm, and `git-remote-duck` into the helper git runs.

A file both sides changed is merged between the base lines both kept. Where equal lines stand
around an edit, a diff can place it at more than one line. Each side's diff to the base has its runs
of added and of removed lines as far down as they go, so that one edit both made mostly stands at one
line for both. It need not, as other edits beside it can keep it from getting there, and then it would
be written twice. So the two sides are diffed with each other as well. Where that diff goes past kept
lines and is shorter for it, the lines it goes past no longer hold edits apart if it shows that the
sides made one change there: one has every line of the other's change, or both added a line the base
doesn't hold, at places those kept lines tell apart. What both changed alike then stands in one gap and
is taken once, and where it can't be told from another edit it is a conflict. Lines that only read the
same, such as the closing braces of two functions, show nothing and hold nothing up. An addition whose
own lines one side all wrote anew shows nothing either, so it may land beside the other's.

Each side's diff to the base is held to `max_cost` and the one between the sides to twice that, which
two sides within `max_cost` of the base never pass. Two texts further apart than that, as a lock file
many changes rewrote, are split at the lines each holds once and both hold in one order, and the parts
between are searched for as many steps together as one search of `max_cost` takes. A part that only one
text has lines in, as a block one side added, is found without a search and takes none of them. Only
what is still too far apart then is `Clash::Searched`. Such a diff between the two sides may not be the
shortest, so then what it shows is taken without asking whether it is shorter.

A merge starts from the best common ancestor. Two histories that merged each other's, or that hold
two merged branches, have several (`walk::merge_bases`, in the order of their ids), and no one of
them knows what the other brought. `walk::squash_bases` answers the same for a branch to land, or
the newest commit of it whose whole tree already landed under another id. `merge::Base` merges them
into one tree first, as git's recursive merge does, the oldest first. Each of those merges starts
from the older ancestors its two sides share, made into one tree by the same rule, and so on down to
where two share one or none: one of several older ones, taken alone, would show an edit both sides
hold as made by each. Where the ancestors clash, the tree keeps the clash. Of lines, only those that
differ stand between markers, and each marker names the commit that brought them, so that it is
never taken for the clash of an older merge. An entry stays as it stood before them, and a file both
added with different modes has the older one's mode. So a clash the two sides settled differently is
a conflict and never one side's silent win. All the commits read for that tree count toward
`Reach::walk` together. `crates/gitcore/tests/bases.rs` holds merges of generated histories to what
`git merge-tree` makes of them.

Text merge conflicts retain every diff3 group's source ranges in `Marked.hunks`
and `Conflict.hunks`: base, target and change, as git unified-diff start/count.
Empty sides sit at the preceding line (0,0 before the first line). `AddAdd`
means both sides inserted at an empty base span; other text groups are
`BothChanged`. Nontext `Clash` values carry no hunks. Target and change are lines of the
two sides' own files, never of the marked text. Base is a line of the file the merge starts
from: the common ancestor's or, where several were merged into one, that merged file's, which
is stored nowhere and holds markers where they clashed.

A history walk, a merge base, a push's fast-forward check and the peeled tags of `ls-refs` ask
the store for `Objects::link` alone: a commit's tree, parents and time, or the object a tag names.
By default a link is read out of the object; a host that keeps links of its own answers these
questions without reading one object.

A question that walks a history more than once (`walk::apart`, `walk::squash_bases`) reads
through `walk::ReadOnce`, so it asks for each commit once. A caller asking several questions of
the same histories hands them all one `ReadOnce`.

A store takes a pack in one of two ways. `server::push` and `server::admit_pack` take it whole, in
any order, and check it before they store any of it. `server::take_pack` takes its entries one by
one from a byte on, until the store answers `CapReached`, and says at which byte the next call
goes on. It asks the store before each piece of work on an entry: to inflate so many bytes
(`WriteObjects::may_inflate`), to make an object of so many (`may_make`), to read a delta's base,
and to keep the object (`keep`). A store that has kept nothing yet in a run refuses none, so each
run gets on. The next call knows of the entries before that byte only the objects they stored, so
each entry comes after every object it names and after its delta's base, which it names by its id.
