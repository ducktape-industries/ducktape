# gitcore

git as a library over one `Objects` trait: objects, packs (read, delta, write), walks,
diffs, three-way tree and text merges, and the server side of the wire
(receive-pack verification, upload-pack). A program that holds repositories links it into
its wasm, and `git-remote-duck` into the helper git runs.

Text merge conflicts retain every diff3 group's source ranges in `Marked.hunks`
and `Conflict.hunks`: base, target and change, as git unified-diff start/count.
Empty sides sit at the preceding line (0,0 before the first line). `AddAdd`
means both sides inserted at an empty base span; other text groups are
`BothChanged`. Nontext `Clash` values carry no hunks. Marker output and
clean-merge behavior are unchanged; coordinates never refer to marker lines.

A question that walks a history more than once (`walk::apart`, `walk::squash_base`) reads
through `walk::ReadOnce`, so it reads each commit once. A caller asking several questions of
the same histories hands them all one `ReadOnce`.
