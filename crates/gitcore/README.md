# gitcore

git as a library over one `Objects` trait: objects, packs (read, delta, write), walks,
diffs, three-way tree and text merges, and the server side of the wire
(receive-pack verification, upload-pack). A program that holds repositories links it into
its wasm, and `git-remote-duck` into the helper git runs.

A file both sides changed is merged between the base lines both kept. Where equal lines stand
around an edit, a diff can place it at more than one line, so an addition both sides made may
stand at one line in one side's diff to the base and at another in the other's. So the two sides
are diffed with each other as well: when they differ by more through the kept lines than that diff
says, only the kept lines it matches too hold edits apart. What both sides changed alike then
stands in one gap and is taken once, and where it can't be told from another edit it is a
conflict; it is never written twice. Each side's diff to the base is held to `max_cost` and the
one between the sides to twice that, which two sides within `max_cost` of the base never pass.

Text merge conflicts retain every diff3 group's source ranges in `Marked.hunks`
and `Conflict.hunks`: base, target and change, as git unified-diff start/count.
Empty sides sit at the preceding line (0,0 before the first line). `AddAdd`
means both sides inserted at an empty base span; other text groups are
`BothChanged`. Nontext `Clash` values carry no hunks. Coordinates never refer to
marker lines.

A history walk, a merge base, a push's fast-forward check and the peeled tags of `ls-refs` ask
the store for `Objects::link` alone: a commit's tree, parents and time, or the object a tag names.
By default a link is read out of the object; a host that keeps links of its own answers these
questions without reading one object.

A question that walks a history more than once (`walk::apart`, `walk::squash_base`) reads
through `walk::ReadOnce`, so it asks for each commit once. A caller asking several questions of
the same histories hands them all one `ReadOnce`.
