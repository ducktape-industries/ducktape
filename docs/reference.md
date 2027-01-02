# Ducktape reference

**A BFT-replicated sandbox for wasm programs.** A network is a set of
validators running the same programs over one authenticated state. Anyone
with a wallet key submits a signed frame; consensus orders it; every node
applies it and commits one root. Two nodes that agree on that root agree on
everything.

Every program is wasm the host runs against its own key space.
Programs speak one bytes ABI ([`crates/kernel/abi`](../crates/kernel/abi)): a
call is bytes in, a reply is bytes out, and reads, writes, blobs and messages
to other programs go through host ops. A program ships as a file the founding
names, and a network swaps one at a block, independently of the binary that
runs it.

## Install

You don't need to build anything to run a node.
[`docs/start-a-network.md`](start-a-network.md) § 1 downloads the stable
release's `ducktape` for this computer, checks it, and goes on from there to a
running network and a first op.

To build it yourself you need a clone of this repository,
[`rustup`](https://rustup.rs), which installs the pinned toolchain and its wasm32
target, and a C compiler (on macOS, the Xcode command line tools). `make` names
what is missing before it builds. A clone from a ducktape network's forge is a
`duck://` link, which git reads through the release's `git-remote-duck`: do that
§ 1 first.

In a checkout of this repository:

```sh
make install-node
```

This puts the `ducktape` binary in `~/.cargo/bin`, with `git-remote-duck` and
`git-duck` linked to it: `ducktape` and `halo` run as git's remote helper for
`duck://` links (`crates/git-remote-duck`) when they are called by either name. A
release also has the helper as a small binary of its own, `git-remote-duck-<platform>`,
for a computer that only uses git: save it on `PATH` as `git-remote-duck` and link
`git-duck` to it.
Nothing it builds is fetched from a ducktape network.

On Linux GNU targets, the node binary links jemalloc for Rust and native
allocations instead of glibc malloc, which can retain freed buffers in
per-thread arenas after bursts of work. The binary keeps one jemalloc arena a
core (`malloc_conf` in `bin/node/src/main.rs`), where jemalloc would keep four:
an arena gives its freed pages back only as a thread asks something of it, so a
node that went quiet holds more of them the more arenas it has. Other targets
keep the system allocator, and so does a halo on every target. On Linux GNU a
halo tells glibc as it starts to keep one arena a core and to give back what is
freed at an arena's end (`crates/halo-node/src/freed.rs`): it hands its work
round hundreds of threads, and glibc would keep up to eight arenas a core, each
with as much freed memory as twice the largest buffer it took back. A program
that embeds a halo and has more than eight arenas before the halo starts gets
the second alone, since glibc settles their number once. No preload library or
allocator tuning is required.

jemalloc runs on pages up to the size it was built for and ends at its start on
larger ones. A build for arm64 Linux, whose computers have pages of 4, 16 or
64 KiB, is made for 64 KiB (`.cargo/config.toml`), so one file runs on each.

## Found a network

A founding file names the network, its cadence, its validators and the
programs it starts with. Every path is relative to the file.
programs' `make wasm-founding` packs a founding: `founding.tar.gz` holds
every program it builds, packed with its view, a `founding.toml` with
only its network, time, key, address and halo address left to fill, and a
`catalog.toml` naming each program and view a founder may pick (setup's
`Catalog` below). A local
network and a hosted one both found from it. Most foundings never touch the
file: a node started on an empty workspace writes its own from the release's
programs pack ([`docs/start-a-network.md`](start-a-network.md), and
[`docs/found-a-network.md`](found-a-network.md) for a server others reach).
`ducktape init` founds from one you wrote. The fields:

```toml
network = "mynet"
time = 1700000000000          # the genesis block's time, unix milliseconds
epoch_length = 64             # blocks per validator epoch
block_time_ms = 1000          # until the validators vote another: `ducktape op valset '{"vote": {"setting": {"block_time": {"millis": 500}}}}'`, from the next epoch on
member_cap = 16               # optional, default 16: the most members (validators and residents) it admits, 1 to 1024, until the validators vote another: `{"member_cap": {"members": 64}}`
queries = "signed"            # optional, default "signed", which answers any key that signs: "open" answers unsigned queries too, "closed" this network's own accounts and computers alone; the validators program holds it from here on (`ducktape vote queries`)
hooks = ["ducktape-industries/activity"]  # optional: founding programs the kernel tells of every frame; the programs role holds the list from here on
# founder = "<key>"           # optional: who founds it, handed to identity and to the programs role: a hex ed25519 key, or the scheme `ducktape wallet new` names, `:` and the key in hex (`ml_dsa65:…`); setup writes it

[[validators]]
key = "…"                     # hex ed25519 public key: `ducktape identity`
address = "tcp://a.example.org:9000"  # optional: where peers dial it; see Reach a node
halo = "a.example.org:9100"   # host:port where members reach it over halo; `init --halo-address` fills this node's

[[programs]]
id = "programs"               # one entry per program; the validators role's params are the kernel's, and the programs role's own `params` file reaches it inside the kernel's `programs::Genesis`
code = "programs.wasm"
roles = ["programs"]          # the roles it fills; a program that fills none leaves this out

[[programs]]
id = "valset"
code = "valset.wasm"
roles = ["validators"]

[[programs]]
id = "identity"
code = "identity.wasm"
roles = ["identity"]

[[programs]]
id = "blobs"
code = "blobs.wasm"
roles = ["blobs"]

[[programs]]
id = "awaits"
code = "awaits.wasm"
roles = ["awaits"]

[[programs]]
id = "halo"
code = "halo.wasm"
params = "halo.params"        # the founding lanes, in order from id 0, each pinned or not
roles = ["halo"]

[[programs]]
id = "access"
code = "access.wasm"
roles = ["access"]

[[programs]]
id = "ownership"
code = "ownership.wasm"
roles = ["ownership"]

[[programs]]
id = "crosspond"
code = "crosspond.wasm"
params = "crosspond.params"   # this network's epoch length, and the links and offers it founds with
roles = ["crosspond"]

[[programs]]
id = "ping"
code = "ping.wasm"
params = "ping.params"        # optional: the bytes the program's init receives

[[blobs]]                     # optional: files the network stores from genesis, handed to the programs role by name; what each is for is that program's to say
name = "reports"
code = "reports_view.wasm"

[limits]                      # optional, and each key in it; a file without it founds on these. `limits = "none"`, among the first keys, founds on none
fuel = 2000000000             # what one frame may spend ("What a run may spend")
memory_bytes = 268435456      # what one run may hold
block_fuel = 10000000000      # what one block may spend
```

The kernel calls programs by role, never by id. The roles are a table, a map
from role name to program (`abi::Roles`; the names are constants in
`abi::role`), so a new role is a new row. A program declares the roles it
fills where it is published: `roles` on its `[[programs]]` entry at founding,
and on the change that publishes it after. The programs role keeps the table
and answers it (`programs::Query::Filled`, which also says of each role
whether it is an office, one a person trusts with more than its program's own
rows; `Query::Roles` answers the offices alone); the kernel reads it whole with
the roster and keeps it in its own state. Founding refuses a role two programs
declare and a table missing a role in `abi::role::REQUIRED` (programs,
validators, identity, blobs, awaits, halo), naming the role; a roster
whose table misses one, or names a program the roster does not run, changes
nothing. Every frame's env carries the table (`Env.roles`); a program looks a
role up by name and gets nothing for a role the network does not fill.

The kernel reads the roster, the roles, the renames and the hooks from the
programs role only at a block where they can have changed. While it reads,
it records every key and range the reading reads, in any program: the
programs role's state, the blobs role's custody of each entry's code, the
roster rows of held code, its own program table and role table. It reads
again at the first block a node applies after it starts, at the block after
one whose writes touched anything that record holds, at the block after one
whose reading left something to try again (a refused read, an entry whose
code the network does not hold yet under a protocol older than `Version::Trial`,
a refused rename, a role a program does not answer for), at the height
the programs role answers to `Lands(height)`, the first height at or after
the one asked where a change it scheduled lands, and at the first height
`Version::Trial` governs, where what a reading decides changes though
nothing it reads does. Every other block would
read the same inputs at a height where nothing lands, find the same and
write nothing, so it keeps what the last reading found, and a replayed block
writes what it wrote when it first ran. A programs role that refuses `Lands`
is read at every block.

Where protocol version 3 (`abi::version::Version::Bulk`) or later governs the
height, a refused admission (identity refusing the program its account, or the
program's init refusing) is kept in the kernel's own state, in the
program's `namespace::UNADMITTED` row: the entry's code, a digest of the roster it was
refused under, and the refusal. A reading tries that entry again only when
the roster differs from that digest, as at a Set of any program, never
because a block passed or a node restarted, so every node decides it alike.
Each refusal is logged once as `admission_refused` under
`ducktape::programs`, and a frame or query that names the program is refused
`unknown_program` with a sentence naming the entry's code and the refusal. A
row whose program leaves the roster goes with it. At a height an older
protocol governs, the kernel writes no row and sweeps none: a refused admission
leaves the reading to try again at the next block, its refusal is logged at its
first block and every 64th, and `unknown_program` names only the program, as
that protocol executes it.

Where the protocol version `abi::version::Version::Trial` or later governs the
height, an upgrade is tried before it lands. The network has to hold the new
code, the code has to load, and for each role its program fills it has to
answer, over the state as it stands, what the kernel will ask it there: a
programs program its roster and a roles table that roster runs, a validators
program seats a network can run on (no more members than the cap, at least one
validator, each a distinct ed25519 key and a member), an identity program the
account a key holds and its own account, an awaits program a ticket, a blobs
program whether it holds that code. From `Version::Told` a programs program has
to answer its renames too. A validators or a halo program is also asked what a
node reads of it through the carrier as it starts. A program that
fills any other role only has to run. Code that fails is refused the way an
admission is: the program's `namespace::UNADMITTED` row keeps the code and the
refusal, the code that ran goes on running, and no call it waits on is
cancelled. A new program whose code the network does not hold is refused in the
same way. The row's digest covers all that decides besides the state: the
roster, which of its programs land as one, the roles it gives, the roles as they
are filled, and whether the network holds the code. The entry is tried again when one of them differs, so
code held after its landing height lands as soon as it is held, and the row
goes once the roster names code that runs.

A role the roster gives to another program is tried the same way, each program
on its own: it takes the roles newly given to it once it runs the code the
roster names for it and answers for all of them. Until then each of those roles
stays with the program that fills it, which goes on running even if the roster
no longer names it, a role no program filled stays unfilled, the kernel logs
`roster_refused` naming the role, and it asks again at the next block. So no
role the network fills comes to name a program that does not run; only a roster
that gives the role to nobody unbinds it.

Where the protocol version `abi::version::Version::Told` or later governs the
height, the kernel tells the programs role what it did with the roster, once, as
the last act of the reading, as `ProgramCall::Kernel` with a
`kernel::programs::Ask`: at the height a scheduled change lands (`Lands` names
that very height), and at each block that began with a change waiting
(`$network/waiting/`). The roster is what the role answers to `At`, `Roles` and
`Renames` together. `Landed` says what the kernel runs is that, save for what it
lists: each name it refused and each role it refused to the program the roster
gives it to, both with the reason, and in `waits` each program whose change it has
yet to take up, a rename by the old name. What waits is neither landed nor
refused: the programs role goes on naming it, the kernel takes it up in a later
block, and that block tells how it ended. The programs of a set that lands as one
(below) are all refused, all waiting or all landed. A role given to a program that waits
waits with it and is not listed; a program the roster removed that still fills
such a role runs on and is in `waits` itself. A name is refused too when it is no
program id or the roster lists it twice, and so is a rename that is due and cannot
be made: its new id is none or runs already, or it clashes with another. Its
program runs on under the old id. A rename is due while its old id runs and `At`
names the new one and no longer the old, since `Renames` goes on answering the
ones made before. One of those is not due again when another program took the old
id since and is removed or renamed on: a program whose place (`place/<id>`) is not
one it landed at under its own id came to that id by a rename. `Refused` says one
of the three could not be read, so nothing took effect at this height and what
waited waits on. Nothing else tells the programs role that a change it scheduled
did not land. The kernel reads the roster again at the next block, so a programs
program that takes the refused changes back names what runs from then on and
nothing is tried again; it reads the hooks after it told, as the role answers them
then. When the role refuses the ask, the kernel logs `landing_unheard` and goes on
as if it had not asked.

Where the protocol version `abi::version::Version::Prepared` or later governs
the height, code that the kernel has not taken in for a program lands only once
a quorum of the seated validators signed that they prepared it. Compiling has no
bound: a small module can be written that keeps a compiler busy for hours, and a
block is final before any node compiles what it lands. So a node compiles new
code beside the chain, and a validator signs once it is done
(`carrier::programs::Act::Prepared`, which the programs role keeps per code). The
kernel asks that role who `Prepared` the codes this height would take in, and
counts the quorum itself, of the validators it recorded for the epoch, since
those are the ones that go on after the landing. The question names its codes, so
nothing else that is scheduled makes it larger; one the role cannot answer at
once is asked again in halves, and a code it cannot answer for alone waits as an
unsigned one does.

Code short of the quorum is in what `Landed` says waits. The old code runs on,
its row `unprepared/<program>` in `$network` names it, and it lands in the block
after the signature that completes the quorum, or at an epoch's first block where
the new validators' signatures do. The programs role is told again at each block
that changes those rows. A role given to a program that waits stays with the one
that fills it, which runs on for that long even where the roster names it no
more. A code nobody can finish is one nobody signs: it never lands and stops
nothing. Nor does a node sign a code whose runs need a deeper native stack than
the 256 MiB each counted run has (`frames.rs`, below), or one that is valid wasm
and that its own compiler makes no module of: what a compiler takes on differs by
processor, so that refusal is the computer's and not the code's. A code that is no
valid wasm every node finds so alike, so they sign it, and it lands as one that does
not load. Code some program runs in
the block it would land in needs no signature, nor does the code its program ran
just before. That is settled in that block and no earlier, since what runs may
have changed by then, so the nodes prepare and sign every code a change waits to
bring, one that runs already with the rest.

A programs program that refuses the question asked of no code at all does not
know it, and that alone takes code in with no signature, so a network can still
Set the build that keeps them. A new build of that role is tried against the
question before it lands, so none that lacks it follows one that has it.

When an epoch closes and the validators program refuses, or names seats
that fail that check, the epoch keeps the seats of the one before it and the
kernel logs `epoch_seats_kept`; the next close asks again. A change to any of
this is a change to what a block does, so it takes a new protocol version.

Where protocol version `abi::version::Version::Upgraded` or later governs the
height, new code moves its program's data in the block it lands in. Once the
code loads and before the roles are asked, the kernel calls `ProgramCall::Upgraded { from }`,
`from` being the code it replaces, from the `System` origin under the per-frame
limits, on new code that exports `abi::upgrade::EXPORT` (an empty function named
`upgraded`; the core fixture SDK's `upgraded!()` writes it). Code without the
export is not called. The call runs before any frame of the block, so a frame
meets the old code on the old data or the new code on what the call left. A
refusal undoes everything the call wrote, in every program, and the upgrade is
refused as above. Data that does not fit one frame is moved a page at a time:
the call moves the first page and the program schedules the next as its own run.
Programs changed at one height are called in the order they land, so one that lands
later still runs its old code when an earlier one calls it, unless the two land as
one. Every run the replaced code left waiting is cancelled; a run of the new code
waits on.

Where protocol version `abi::version::Version::AsOne` or later governs the height,
programs that each need the new code of the others land as one, all of them or
none. The programs role says which do: `AsOne(height)` answers with sets of names,
which the kernel asks for with a roster that brings new code, and the kernel knows
nothing of why they need each other. A set takes its turn where the first of its
programs stands. It begins once the network holds every new code, a quorum prepared
each of them and the block has room. Short of a signature or of room all of them
wait. As it begins, each of them has its new code, and the roles the roster gives
it, before the first of them runs. Then the programs that never ran are registered
and run `init`, the others are called with `Upgraded`, each kind in the order in
which programs land, and at last each one is asked what the roles it fills need, as
an upgrade alone is. A refusal anywhere takes all of them back to where they stood:
the codes, the roles, all they wrote in any program and the calls they left waiting.
Each is then refused, one for its own reason and the others for that one's, and the
block holds one receipt for each, the refusal. Once they land, the calls their old
codes had parked before the set began are cancelled. A program of a set that is
renamed in the same block is renamed first: while the rename has no room the set
waits, and where it is refused so is the set, with those whose own rename still
waited. The name refused is told as a rename alone is, and the kernel keeps no refusal
under it, so the set is tried again once that name is free.

A name stands in one set at most, and the roster of that height lists it; its code
may be the one that runs, when only its params change, and then it shares what
becomes of the others. An answer that breaks this, or a refusal, leaves the roster
unread (`Refused`), since one by one these programs would break each other. Of block
0 the answer is no set, whatever the chain holds, so a build that refuses even that
does not know the question, and its programs land one by one. A new build of the
role that knows it is asked it before it lands.

As that version begins, before the roster of that block is read, the kernel calls
every program that runs and exports it, `from` being the code it runs: its code may
have landed while an older version governed and nothing called it. Each call has a
frame's budget and comes off the step that lands the roster's changes ("What a run
may spend"). A program the block has no room for stays in `$network/untold/` and is
called in a later block, before that block's roster is read. A refusal undoes what
that program's call wrote and nothing else, keeps its code, since there is none before
it to go back to, and is logged as `upgraded_refused`; it is not asked again. A
network founded at the version has nothing to move, so its programs are not called.

Under a protocol older than `Version::Trial` an upgrade is not tried: code that
does not load leaves the old code running but still cancels the calls it waits
on, code the network does not hold drops the running program until it is held,
and a block that closes an epoch whose validators do not answer, or seat more members than the
cap, is not applied.

A node reads the validators and halo programs through the carrier as it
starts and runs. When one refuses such a read, or answers a shape the node
does not read, the node stops with `Error::Role`, naming the read, the
program, its role and the refusal; when the program could not read the
node's ask, it says to Set the newer program on the running nodes before
starting this node.

Before an op runs, on a network that binds a program to the access role, the
kernel asks its target program what the op touches (`ProgramCall::Access`, answered as `role::access::Need`s: a key in the
program's own space and whether the op writes or deletes it). When the answer
names anything, the program filling the access role checks it for the parties
the frame acts as (the account, and the sending program for a message) before
the op runs, as part of the op: a refusal refuses the op, and the check's
writes fall with a refused op. The access program keeps the lists owners set;
the owner of a key and the list that holds until one is set are the target
program's to say (`ProgramCall::Resource`), which the access program asks
through `HostOp::Resource`. A key shaped like a path answers to the nearest
list on it or above it, and no list anywhere means anyone may act. A query is
never checked. With no program bound to the access role, the kernel asks no
target program and checks no op. A roster that removes a program unbinds every
role it fills in the same block, so removing the access program lifts the
per-op check as unbinding the role does.

Every key a program writes is shared unless the program claims it as it
creates it: `HostOp::SetOwned { key, value, kind }` writes as `Set` does and
claims the key as an item of `kind`, while `Set` and `Delete` claim nothing.
While an op runs, or a parked op resumes, on a network that binds a program
to the ownership role, the host notes each key the run touches. Once the run
returns, it looks whether the ownership program holds a record for each, in
that program's state at `role::ownership::record_key(program, key)`, or at the
same key under each id the program was renamed from, followed once a run
through the rows at `role::ownership::follows_key(id)` (each a borsh
`ProgramId`, the id `id` was renamed from) that the ownership program keeps for
records it has not moved yet. Before
anything the run emitted is delivered, the host makes one call to the ownership
program, `role::ownership::Op::Guard`, from the `System` origin: the program
written, the frame's origin and sender, and each key the run created with a
claim or changed while it had a record, with the kind it was claimed as,
whether it held a value before the run and whether it holds one after it. A
claim on a key that already held a value is an ordinary write. The ownership
program decides; its refusal undoes the run, and a guard that sends, calls,
defers or parks is refused. A run that claimed no new key and changed no
recorded key makes no call, and the kernel's own runs (`System` origin), a
message the program filling the validators role sent, and the ownership
program's own runs are not guarded. The ownership role is an optional row: on
a network that binds no program to it the host notes nothing and makes no
call, `SetOwned` writes as `Set` does, and every frame
runs as it would without the guard. As the kernel admits a
program, at founding or later off the programs role, it gives the program an
account: the identity role's
`RegisterProgram`, executed with the `System` origin. Once per frame the host
asks the identity role who the frame acts as, `Account(key)` for a signed
frame and `OfProgram(program)` for a message or a reply, and passes the answer
as `Env.sender`; a refusal rejects the frame, and a key that holds no account
runs as no one (`None`). A program may send a message as another account
(`Message.acting`, the program SDK's `emit_as`): the host asks the identity role
`Runs { program, account }` and runs the message as that account only when
the role answers with it, so a program account whose script calls a program
acts through that program with no key held anywhere. For a person's account the
role answers so to nobody but itself, for an op that person let somebody send as
them (programs `docs/roles.md`). Each role program's interface is its
contract crate in the programs repository (`crates/system/<name>/contract`, `crates/app/<name>/contract`);
abi keeps only what the kernel and the carrier send it (`abi::kernel`, `abi::carrier`), and the walk
through them is programs `docs/roles.md`.

While one block runs, the host works out a question once (`answers.rs` in the host crate). What the
kernel or a program asks of a program is kept with the rows the answer read, the rosters of the blobs
it read among them, and is given again until one of those rows is written or a write of one is undone.
Whoever is given it pays the fuel it burned the first time, or nothing where the network sets no
limits and counts no fuel, and is kept as a reader of the bodies it read, so a frame's receipt, its
fuel and the block's root are the ones that asking anew would give.

Egress delivery can answer whole, deliver events individually, or deliver batches of
ready events. Both streaming modes use the same node-side SSE transport; the egress
program owns callback encoding and ordered delivery.

A program can wait for another program's answer. Its `execute` is an async
Rust function (the program SDK's `awaiting_program!`), and each
`ctx.call(target, op).await` takes a ticket from the host. A call may act as
an account the program runs, as a message may (`call_raw_as`), and the host
asks the identity role `Runs` the same way. A program may instead carry an op
of an account it runs (`HostOp::Carry`, the SDK's `carry_raw_as`): the host asks
`Runs` the same way, and the called program sees that account as its sender and
no program as its origin (`Origin::External` with no key), as if the account
had sent the op itself, so a program that relays its accounts' ops lends them
none of its own program's powers. When the run ends still waiting,
the host runs each called program with `Cause::Call { ticket }`.
A called program that answers in that run, with its output or its refusal,
resumes the waiting program in the same submission. One that cannot answer
yet calls `defer` and keeps the ticket. The host then keeps the waiting
program's memory, only the 4 KiB pages that differ from a fresh instance,
packed as one blob of kind `parked` that the holder `$parked` holds on the
line `frame/<id>` (the row `blob/<id>` in `$parked` names it), and tells the
awaits role which tickets the frame waits on. Only the blob's id sits in the
commitment, so a commit never re-copies an image, and a joiner fetches the
blob as it fetches every blob its state names. On a network whose layout
height is still ahead (the `layout` height of its imported protocol history; a
founded network has the layout from block 0), a frame keeps the packed image in the
row `image/<id>` instead; one parked that way still wakes, and moves to a
blob the next time it parks. Later
the called program sends `resolve`, a message to the awaits role. That role
checks that the sender is the program the ticket called, and the host keeps
the answer for the frame in `$parked`. Once the submission that resolved the
ticket has run and stands, the host restores the memory and resumes the
program, in that submission's receipt but as a run of its own: at depth 0, on
a frame's whole fuel, so neither the resolver's fuel nor a long chain of
waits decides whether a waiting program hears its answer. A resolver that is
refused gave no answer. A frame takes every answer already kept for it
before it parks again, and moves once after each submission and once more at
the block's end, where answers that scheduled runs, expired reads and code
changes gave are settled too; one it has not taken by then, or that a block
with limits had no room for ("What a run may spend"), stays kept for the next
block, where the accounts that wait take turns. The kernel's own calls to the awaits role run at depth 0 on a
frame's whole fuel as well, never on the caller's. A ticket stays open until the called
program answers it; the kernel puts no deadline on a wait. A frame that finishes answers whoever waited
on it: the emitter of a message that wanted a reply is owed its `Completion`
and a waiting caller its answer, both settled the same way. When the programs role gives a
program new code, the host ends every frame that program had parked and
answers each waiter with a refusal, as it does when the program is removed.
Nothing else ends them: `$parked` names a frame's program, and the caller of a
`$reads`, by the program's place, which a rename keeps, so a renamed program
goes on waiting and hears its answer under its new id. A program tells from its
code alone whether what it waited for was cut off. From `Version::Limits` a
block cancels the frames of a changed program only while it has room and goes
on in the next; an answer that reaches one of them first ends it the same way,
whatever code the program runs by then. Each run between two waits is its own
transaction, so a refusal undoes only the run it ends, and it pays for storing
and restoring the frame ("What a run may spend").

A program can call the kernel's `$reads` target when its network's
`READS_FROM` activation height is reached. `Read { target, query }` parks the
caller while a validator runs the query outside block application:
its reads worker hears each read from the writes of the block that opened it
and runs the query on the RPC runtime, off the block threads' CPUs.
A reply no longer than one piece of the blob store (`blob::FRAME_BYTES`) comes in
the frame that answers, `Reply { id, at, body }`: the block that takes it makes the
reply a blob, holds it for the caller and resumes the caller, so a read waits for
one frame of the validator's. A longer reply travels as a blob beside `Answer`,
which names it and puts it in custody, and `Ready` resumes the caller once the
blobs role holds it. Either way the caller is told `Read { entry, at }` and reads
the reply by its blob. Below `abi::version::Version::Replied` every reply takes the
second way.
`Prepare { body, hash, kind, chunk_bytes }` uses the same ticket lifecycle for
pure byte chunking, framing and hashing outside block application. The chunk
size is nonzero and the kind follows the blob kind grammar. Preparation
produces an ordered `Prepared { size, chunks }` reply and the chunk products;
repeated chunks retain their order. `PreparedAnswer` registers reply and
products in one blobs-role bundle as the requesting program. Preparation
`Ready` waits for that recorded bundle's custody, even if its reply was
already held elsewhere, then holds the reply for the caller and resolves
the ticket with `Read { entry, at }`. The kernel put a read's bundle in the
caller's name, so from `abi::version::Version::Growth` on it also ends that
bundle's custody: an answered read's as the caller holds the reply, an
answer's as another lands in its place, and an expired read's as it expires. A
preparation the caller took is the caller's to end, with
`Release` or `Taken`, because only the caller knows when it holds the products.
Ordinary `Read`, `Answer`, `Ready` and
its parked rows retain their wire shapes. An answer is one validator's word: no
block replays it and no other node checks it, so it is worth less than what a
block itself reads, which more than two thirds of the validators sign, and one
changed validator can make an answer up. A member that joined by invite answers
nothing. Every validator
of the epoch may answer (`Responders::readers`, `Responders::preparers`), and
the first answer the validators hold the bytes of ends the read. A node runs one only when its
turn comes: the turns start at the ticket's own place among the validators and
pass on when a block shows that every validator before it has stopped signing,
so one validator runs each read while all sign, and a stopped one holds none
up.

A read or a preparation ends with its answer and with nothing else: no count of
blocks refuses it, so its caller waits for as long as the network has no
validator that signs, or the query itself never ends (a network without limits
stops no query, "What a run may spend"). The validator whose turn it is always
answers. A query that refuses is answered with its refusal. A node that cannot
run it (its state does not read, a blob the query reads is held by no member),
or that refuses its own answer (one larger than a block carries), answers with
a refusal that says so. Only a node that is stopping says nothing, and its turn
passes on as it stops signing. The bytes of a reply an answer only names are at
first on the node that gave it alone. If that node is gone before another has
them, the validator whose turn it is finds no member holding them and answers
again, and a block takes that answer in place of the first for as long as the
blobs role does not hold the first (the bundle, for a preparation). A caller
that is gone by then leaves nothing behind: the answer closes its row.

Below `Version::UntilAnswered` a row carries the block it is due at, `reads::WAIT`
blocks after it was made, where a block's end refuses it to its caller, answered
or not; an answer whose bytes were lost is not given again; and a pinned member
answers alone. Who answers a row, and whether its answer may be given again, go
by the version that runs at the block that takes the answer, so a row asked
below the version is answered by its rules once it runs, and still ends at the
block it is due at.
Below protocol version 4 (`abi::version::Version::ValidatorsAnswer`) the
epoch's assigned member (`reads::assigned` over all members, invited ones
included) alone answers, as those blocks ran. A network that ran before a version
moves to it by its validators' vote. From `Version::Running` on that is the vote
for the core that brings the version, then the vote that begins it, both in the
network's settings (valset's view, in the app under Settings, Networks).
Preparation and ordinary `Read` each keep a pin of their own, which names the
validator that answers first the rows made from its block on; the others follow
it in turn once it stops signing, since a member that answered alone would leave
a read waiting for as long as it is gone. A pin that names no validator changes
nothing: no block shows such a member stopped. Below `Version::UntilAnswered`
those rows are the pinned member's alone while it belongs to the epoch, and the
network refuses them where it does not. Rows made before the pin are answered as
if there were none. A network's pins come from its imported protocol
history (the validators' vote `Import`, its `preparation_responder` and
`read_responder`, each a block and a member key). A pin is the vote's standing
choice of who answers, not a rule version, so it holds from its block on, past
the import's first activation; the current protocol honours it.
Replay retains these heights and the earlier reads activation; a binary
without the pin semantics cannot safely replay blocks at or after them. Answer-height checks remain unchanged; the responder
does not receive target mutation authority. `$reads` activates at the block the imported history names, or at the
network's first activation when it names none.
Every block applier must install these semantics before the activation block.
Historical replay must retain that height after activation. The native worker
is part of the node executable; installing program code does not install it.

A program can schedule a run for a later block through the program bound to
the scheduler role (programs' `scheduler-contract`), an optional row. It sends that
program `Schedule { height, target, payload }` (the program SDK's
`ctx.schedule`) and gets back an entry id; the scheduler records the sending
program as the entry's owner, so a program schedules only as itself, and it
refuses a height that is not later than the current one. Only the owner may
`Cancel` an entry, and only before it runs. At the end of each block, after
its submissions and hooks and before the epoch step, the host asks the
scheduler `Due { height }` page by page and runs each entry still due: a
frame from `Origin::Program(owner)`, acting as the owner's account, with
`Cause::Scheduled { entry }`, executing `payload` on `target` under the
network's per-frame limits, if it has any. A network with limits asks for one entry at a
time while the block has room and goes on in the next one, so there the scheduler decides
by the order it answers in who waits; each entry runs once. A refused run undoes only its
own writes. The
host then sends the scheduler `Ran { entry, receipt }` from the `System`
origin, and the scheduler keeps the receipt on the entry; the block does not
carry the receipts of scheduled runs. From `Version::Told` a scheduler that
refuses `Ran` is told once more with the outcome alone, no output, events or
nested receipts, so an entry whose receipt it can't take still counts as run. A
scheduled run may schedule entries
for later heights. On a network that binds no scheduler role nothing runs.

A rename (the programs role's `Renames(height)`) lands at the start of its
block, before any frame. The host tells identity `RenameProgram`, then calls
`ProgramCall::Renamed { from, to }` from the `System` origin on every running
program whose code exports `abi::rename::EXPORT` (an empty function named
`renamed`; the core fixture SDK's `renamed!()` writes it), so each program that
stores program ids follows the rename in the same step. A refusal by a program
that fills a role, identity among them, undoes the whole step, and the rename
is tried again at the next block while the programs role still names it: those
programs keep what a renamed program is allowed and owed under its id (its
account, who may write its keys, its open calls, its booked runs). A refusal by
any other program undoes only what that program wrote: the rename lands, the
block's receipts hold the refusal and the kernel logs it as `rename_unfollowed`, so a program the roster binds to no role
cannot hold another's rename. While a rename is held, each role the roster
gives the new id stays with the program under the id it still runs by, so a
role never names an id that does not run. Below `Version::Trial` a refusal by
any program that follows undoes the whole step, and the roles name the new id
while the rename is held. The calls start at the network's `renamed_from`
activation height.

A rename moves the id and leaves the rows: they stay under the program's
place, the name its state was first kept under, which the row
`place/<new id>` in `$network` holds. So a reader that has a program's id finds
its rows, and what a block wrote to them, at that place:
`host::Source::get`, `host::Source::scan` and `host::Applied::wrote` take the id
and go there, and find nothing by a place's own name, which is no id; whoever
reads a view or a block's writes directly asks `Source::place_of` first. While a rename is refused and tried again, the program still runs under
the old id and the roster already names the new one, as the roles do below
`Version::Trial`, so both ids resolve to its place too. A lookup by the id
alone finds nothing, and an empty answer
there reads as "nothing claims this blob" or "no grant". A host asks the
programs role for its renames when it opens and in every block that folds the
roster. A state a node joins is asked once it is verified and its code is held,
before `statesync` hands the node over.

From the network's `follows_from` activation height, a frame, a message, a
scheduled run, a parked frame's resume or a query that names the old id of a
rename the programs role still holds reaches the program under its new id.
From its own `calls_follow_from` activation height, a call another program
awaits or carries follows the same way, and its ticket names the new id, so
the renamed program resolves it. The
node's JSON layer (`ducktape op`, `ducktape query` and
`ducktape mcp`) finds such a program's schema the same way, through the programs
role's `renames` query, and sends under the name it was given. A watch or a
subscription to a program's changes by the old id is told the writes of the
place the new id holds, so a reader keyed by either id hears the same changes.

A hook is a program the kernel tells of every frame a block carries, after
the frame has run: with the roster it asks the programs role `Hooks(height)` and
tells every hook it named of each frame with an `abi::hook::Record` (the
height, the frame's position in the block, its signer, the account it acted
as, its target and whether it applied), from the `System` origin. A hook
whose code exports `abi::hook::BATCH_EXPORT` (an empty function named
`hooks`; the core fixture SDK's `hooks!()` writes it) is called once per
block, after its frames and before the scheduler, with `ProgramCall::Hooks`
and every record, on `HOOK_FUEL` per record. Its writes land after every frame
of the block, so a frame that reads its program in the same block sees the
state the block started from. When it refuses that call, its
writes are undone and it is told each record alone, as any other hook is.
Any other hook is called after each frame with `ProgramCall::Hook` and that
frame's record, on a fixed budget of `HOOK_FUEL`, so a frame reads what the
hook wrote for the frames before it. Whether a hook takes batches is a
property of its code, so a block replays as it ran under the code its height
ran. A hook never changes the frame: one that refuses, traps, spends its fuel or sends a message has
its own writes undone, and the block goes on. The founding file's `hooks`
seeds the programs role's list; a running network hooks or unhooks a program
through the programs role like any other change.

Each node keeps an activity index of its own, in `activity/` under its data
directory, which no commitment covers and state sync never ships: each frame
a block carried that acted as an account (its height, position, time, signer,
target and whether it applied), newest first under that account, each
account's count of frames per program, and the refusal of each such frame that did
not apply. The host returns a
block's records with its receipts (`host::Applied`'s `records`), and a thread
of the node's own writes them after the block, so the index may lag the chain
but never holds a block up, and logs `activity_lag` when it falls more than
an epoch behind, once until it has caught up again. An index that has not opened yet
answers `not_yet`, and one that could not open answers `corrupt` with why until the node
starts again; `/v1/health` names the same (`activity`). `POST /v1/activity` reads it: a borsh
`noded::wire::activity::Query` (`Acted` and `Used`, each a page resumed by its
`next`, `Indexed`, the first height whose frames it holds and the newest it has
indexed, and `Refusal`, why the frame at a height and position did not apply)
answered by a `Reply`; `Frames` and `Signed` answer `unsupported`, since
`/v1/blocks` lists every frame a block carried. A page of either list holds at most
`noded::wire::MOST_LISTED` rows, and as many when its ask names no limit. An index opens at
the node's tip, seeded from the `activity` program's tables where the network
still runs that program, so a node's history starts where its index did. An
index an older build kept also holds every frame network-wide and by signing
key: it lets go of those rows once, a block's frames at a time, as it opens.

A node that is no validator of the epoch a block opens, and whose data
directory takes a reflink, keeps a snapshot of its state in
`snapshots/<height>/`; a validator makes none, since the clone holds its
writer up. A snapshot's `runtime/` holds every program's commitment files (the
runtime partitions `state::commitments` lists) as they stood at an epoch's last
block, and no file is looked at to learn whether it changed: every one is made,
written and removed through the state crate's `Partitions`, which notes it, and
`Store::touched` names those noted since it was last asked. So an epoch's
snapshot costs what the epoch touched, however much the network holds.
At the last block of each epoch, after that block's commit and the next epoch's
seating, and before the next block's commit, the writer clones each file
touched since the snapshot before it. The keeper, a thread of its own off the
block CPUs, lays those clones over that snapshot, takes out the files the epoch
removed and the partitions of programs that are gone, and writes its
`manifest`, a borsh `statesync::Manifest`: the tip and each program's sync
target, the root and op range its operations give. Beside it, `anchor` holds the
borsh `statesync::Anchor` that finalized that tip, captured by the writer.
The snapshot appears whole by a rename, and the node serves it from then on,
in place of the one it was laid over. A download reads a snapshot that does not
change: while one reads the newest, the next is laid over a hard-linked copy of
it, and the keeper removes the older once the last download returns it. So a
node keeps its newest snapshot and each older one an open download still reads.
The first snapshot after a start, after the node was a validator, after a join
and after one that failed has none to be laid over: at the last block of that
epoch the writer only starts the noting, and the keeper clones every file
beside the blocks, one at a time and each request to it first. What a block
touches meanwhile is in the clones of the next epoch's last block, which makes
the first new snapshot. The newest one a run left behind is served until then.
A node that already knows a later epoch's last block is finalized (it is
catching up) skips the snapshot, since the next one replaces it; marshal's
finalized tip reaches the writer through `Chain::finalized`.
A node whose filesystem refuses the clone logs `snapshot_unsupported` once,
clears `snapshots/` and makes none until it restarts. One that fails logs
`snapshot_failed`, and the next epoch starts from a copy of every file again;
the snapshot before it is served meanwhile, unless it was already being laid
over.

`POST /v1/snapshot` answers the newest snapshot in one stream. It takes a
borsh `noded::wire::snapshot::Ask` and answers its head as a length-framed
borsh `statesync::Head` (the manifest's tip and targets, with the certificate
that finalized the tip, kept beside the manifest), then each file under the
snapshot's `runtime/` in
the order of its path, as a length-framed `wire::snapshot::Part` (its path, its
length and where its bytes start) followed by those bytes, then an empty
frame. With `?logs` the files are those a joining node takes in: each program's
log, where each operation lies in it, and where the tree over it begins (the
partitions `state::copy_of` answers a name for), without the tree, which a joiner
makes itself. A joiner asks `?logs&packs`, for it reads the packs a log's older
operations lie in. A build from before packs would take the operations after them
for the whole log, so a snapshot that holds one (`state::holds_packs`) is refused
`not_found` to an ask without the word `packs`, and that joiner syncs by proof. A
word a node does not know changes nothing. A node built before `?logs` sends every file to that ask too, so a
download writes the ones it takes in whatever else it is sent, and a joiner that
asks as earlier builds do is sent them all.
A download holds the snapshot it reads until its answer ends, however
many newer snapshots land meanwhile, so a slow download reads the snapshot it
started whole; the snapshot goes once no answer reads it and a newer one serves.
An `Ask` whose `resume` names the snapshot's height,
the last file a broken-off download holds and that file's length is answered from
there; one naming another height gets the newest snapshot whole.
`noded::fetch_snapshot` asks so and writes what it takes into a directory (`manifest` and
`runtime/`), resumes from whatever that directory holds and answers the head. Nothing fsyncs a
snapshot, so a node that restarts serves its newest one only if its manifest
decodes and names that height and its anchor decodes (`snapshot_unserved`
otherwise), and removes the rest. A snapshot left by a build that wrote no
anchor is not served. A node with no snapshot refuses `not_found`.

```sh
make -C programs wasm-founding                      # a programs checkout; a hosted network's is at a commit on forge `main`
tar xzf programs/target/wasm32-unknown-unknown/release/founding.tar.gz
ducktape identity --create                          # mint this workspace's node key
$EDITOR founding/founding.toml                      # network, time (`date +%s000`), that key, this node's address
ducktape init founding/founding.toml --halo-address a.example.org:9100   # found the network in $DUCKTAPE_HOME
ducktape run --listen 127.0.0.1:9000 --http 127.0.0.1:8844 --halo 0.0.0.0:9100
```

A network's name is its `duck://` label: one or more of `a-z`, `0-9` and `-`
(ducklink `network_label`). Founding refuses any other name, and a node refuses
to start a workspace whose network has one.

To keep a node running after its terminal and the app close, `ducktape service
install` registers the workspace's node with the OS's service manager: a
LaunchAgent `industries.ducktape.node.<id>` on macOS, `ducktape-<id>.socket` and
`ducktape-<id>.service` under systemd --user elsewhere, where `<id>` is the first
four bytes in hex of the SHA-256 of the workspace's absolute path, so each
workspace is a service of its own and every verb acts on the workspace it is
given. A service already running as install would define it is left running. Each runs
`ducktape --workspace <workspace> run` with the workspace's own `bin/ducktape`, or
with the binary install ran as where there is none, starts it
again at each login and after every end that was not asked for, however often it
fails (ten seconds apart), and appends its output to the workspace's
`service.log`. The LaunchAgent names the desktop app as the one it belongs to, for the list of Login
Items in System Settings, where macOS would name a signed `ducktape` by its publisher alone. A node that `start` or a terminal runs ends only once its service is
defined, and `start` runs it again where the service manager then does not take it.
`node_home::service::registered` reads the definitions back as
the nodes kept so, which is how `ducktape nodes` and the desktop app find a node
they did not make; the app has such a node serve on where it last answered
(`Workspace::keep_http` puts that address in `node.toml`), whatever a flag or the
file named. The service manager holds the node's `http` socket (the
one `node.toml` keeps, settled first as setup does) and hands it to the node,
so the node answers from the moment install returns. Where another program has that port at a
login there is no socket to hand: the node asks for the port itself, ends without it, and is
started again until it has it. Where one has it as install runs, systemd refuses and install
fails, while launchd starts the node all the same, which comes to have it as at a login.
Install prints one line of JSON: `address`, the URL the node answers at, and `setup_code`, the code a
workspace that founded and joined no network waits under (`null` once it has).
`ducktape service status` says whether the service manager runs the node,
`ducktape service stop` stops it until the next login, install or start, and
`ducktape service uninstall` stops it and removes the definition, keeping the
workspace. Each answers once the service manager holds nothing of the node's any more, its `http`
address included, so whoever asked may take that address, or install again, at once. launchd closes
the address a moment after the node has ended and tells nobody, so on macOS the stop waits on a
connection there, which ends as launchd closes it. macOS also keeps a port on which launchd listened
from everyone but root for some 30 seconds after the last connection there has closed, so a node leaves
its port to any user (`SO_REUSESHAREUID`). One that serves at every address (`0.0.0.0`) does not, since
another user could then listen at one of them while it runs: its port is free only after those seconds.
Install's JSON also names `workspace`, the folder it installed, and `pid` and `started` as start does.

What a computer does for a node on it, from its first start to its stop, is
`node_home`'s, and each verb below only prints what that answered, so the command
line, an agent and the desktop app each have all of it with neither of the others
there. None of it is an op. A node that is down hears no frame, and no network learns
anything from its start or its stop; what a network does hear, that a node takes
another core or leaves for good, is an op like any other (valset's `CoreUpdate` and
`leave`).

`ducktape start` has the workspace's node run. Where the service manager keeps the
workspace, it is told to start the node and goes on keeping it, and a definition that
names another program than the workspace's own `bin/ducktape` is first written over
with that one. Such a node is handed no hold, so start and install answer before it has
taken the workspace; until it does, `nodes` says that it starts and `watch` waits for the
process the manager runs. The manager also starts a node by itself, after a crash or a
program that did not run, and a start or a stop that comes then takes the process the
manager names for the node until the node has written its own record. That record says that a
node serves before the node answers anyone, so whoever it answers can read there that it
does, as the app reads it when a node it lost answers again. Any other node start runs in a
session of its own, apart from whoever asked, so it goes on when the asker ends, until the
computer restarts: one that has to come back by itself is one for `service install`. What start starts is the node's
keeper, `ducktape --workspace <workspace> run` on the program install would take. The
keeper runs that same line as its child, the node, and runs it again for as long as
that may mend it: when it ended `crashed` or `outdated` in `watch`'s words below, and
when it failed but its next start runs another core, as one does after a voted core
that ended before its work here was done (the last core that worked runs then). It
ends with a node that was stopped or that failed any other way, which stays down. Both
append to `service.log`.

Start takes the workspace's hold, binds the `http` socket `node.toml` keeps
(a free one while another program has a picked one, "Configure a node") and hands both
to the keeper the way systemd hands a socket: `LISTEN_PID` names
the process, `LISTEN_FDS` counts the descriptors from 3 on and `LISTEN_FDNAMES`
names them `http:hold`. The keeper keeps both and hands them so to each node it runs,
which it names itself to in `DUCKTAPE_KEEPER`, so a node that comes back answers where
it did. A node takes descriptor 3 as its HTTP socket whatever
its name, and the one named `hold` as its hold; handed none, it takes the hold
itself. It keeps the numbers 3 and 4 its own for as long as it runs, handed anything or
not (`service::reserves_what_it_hands_on_at`), since it hands the core it becomes both
there: a library of macOS may guard a descriptor it opens, and whoever puts another one
at that number is killed. On Linux the keeper first moves itself, as the same process,
into a cgroup the user's systemd delegates to it (see the halo's cgroups below),
so `LISTEN_PID` still names it, and its node runs there beside it. Start prints one
line of JSON: `address`, `setup_code` and `workspace`
as install does, `pid`, the process a stop goes to, `started`, false when a node
already runs there, and `renewed`. The `address` of one that already runs is the one
its run wrote in `http` as it bound it, one that waits for its founding too, or,
before it has, the one `node.toml` keeps.

On macOS a node that is kept so, by launchd or by `start`'s keeper, runs under a small app,
`Ducktape node`, and so does a halo that `halo service install` keeps. macOS lets a program reach
the devices on its computer's own network by who answers for it: the app that started it, as that
app was then, or, for one launchd starts, the program itself, each build of it another one. Under
neither would a node keep what its person once allowed: a new version of the app that started it
cuts it off with nobody asked, and launchd's is asked about again at every core. So as it starts,
the process `run` was started as turns into this app, with its pid and all it was handed, and the
app runs the node as its child (`node_home::mac_app`). macOS then asks once, by that name, the first
time a node there sends to such a device, and the answer holds for every node of the account,
whatever core or app comes later. Whoever is at the Mac's screen answers: a Mac reached over ssh
alone asks nobody until then, and its nodes are reached every other way meanwhile. The first node to
start makes the app out of its own program, signed for this Mac alone, in `~/Library/Application
Support/industries.ducktape.node`, and no later one exchanges it. It has an identifier and a UUID of
the account's own, since macOS finds the answer that holds for a process by these: two accounts' apps
made by one release would share one answer, while an app made anew for an account has the one given
before. `ducktape remove` deletes it with the last of the account's nodes that `ducktape nodes` finds
and the last halo launchd keeps. All it does is run what it is told, hand it each stop and end as it
ends, and a node whose app is gone ends too. It runs nothing again: `start`'s keeper does, so where that
runs the app, it stays the keeper the node's record names and a stop goes to, since a keeper that has
heard of no stop starts the node anew. Under launchd the record names the app, which is the process
launchd keeps. To the node `DUCKTAPE_KEEPER` names the app, which is what an earlier core that takes its
place looks for, and `DUCKTAPE_APP_KEEPER` whoever keeps the app. Where the app can't be made, or the
Mac does not run it (each start tries it on `true` first), the node runs without it and its log says why
(`app_unmade`). A node that `run` starts in a terminal is left as it is: macOS lets what a terminal
or ssh runs reach those devices unasked.

`ducktape start --renew` first puts the release channel's `ducktape` in the
workspace's own `bin`, beside the `release.signed.json` that names it. One there that
a signed file beside it names, of a release as new or newer, stays; any other is
exchanged, among them one that nothing there accounts for, however new it is. It takes
only what the release key signed ("Found a network" says how), and where the channel
is not reached, the key did not sign or a download is not what the release names,
nothing is changed and nothing started. It is how a node whose program is broken or
too old to start comes back, one its service starts again and again among them: a node
that runs but does not serve is ended, and started on the program just put there. A
node that serves is left as it is, with `renewed` false, since its core is its
network's vote to choose. One whose workspace adopted a core starts on that core all
the same; where that is the broken one, `ducktape core use-installed` has the next
start take the file instead.

`ducktape stop` has the node stop, through the service manager where that keeps it,
waits until it lets the hold go, and leaves `stopped-in-app` in the workspace, by which
whoever starts nodes on this computer unasked, as the app does, leaves it down. The
next process that takes the hold removes it. Starts, stops and installs of one
workspace go one at a time, by a lock on its `turn`: a start during another waits and
answers the node that one started. Only what has a node run, a start, an install or another
holder, makes a workspace: a look at one, a stop, an uninstall and `--renew` find a folder that is
gone and leave it gone. `ducktape nodes` prints each node on this computer as
a line of JSON, down or not, read from its own workspace: the ducktape home's own, those
the app keeps there and those the service manager keeps anywhere. One that does not read
says why under `unread` and hides no other. `ducktape get FOLDER` puts the release's
`ducktape` and `ducktape-found` in a folder with the names git runs `ducktape` by,
checked and exchanged as `--renew` does. What other commands stand beside them is the
release's to say: whichever its signed file names under `commands` for this platform go there
too, by the name each has there, and no code here knows one. Today that is `ducktape-sealed`,
which reads and writes a person's encrypted conversations, folders, mail and secrets with their
wallet key (programs `crates/lib/encryption/ducktape-sealed`).

`ducktape remove` takes the workspace's node, or the halo of one that runs a halo alone, off this
computer: it stops, the service manager lets it go, and what it wrote in the workspace is deleted,
its key and its copy of the chain among it. That is this computer's alone to do, which no frame
reaches; leaving the network is a frame, and comes first. Remove asks the node what its network
counts it as (`node_home::removal::counted`): it refuses while the network has a seat for its key or
lists its halo, and where the node does not run to answer (a halo the network took off its list has
ended by itself and is asked nothing), and waits for the close of an open epoch
that still needs its votes, since the validators left cannot finish one without them. A network's
last validator goes only with `--ends-network`, which ends the network for everyone, and `--anyway`
goes on whatever the network says. Every name a node or a halo writes stands in
`crates/node-home/src/names.rs`, where its writer takes it from; a file that is none of them stays,
as a wallet in `keys/` or what an operator put in a halo's `outside/` does, and is named under `left`
in the JSON it prints. The halo beside a node keeps a workspace within its own, which is taken apart
the same way, and a folder goes with the last of its files. The locks and the key go last, so nothing
starts there while the rest goes and a removal that was cut short can be run again.

`ducktape watch` waits until no process keeps the workspace and none that was started
for it still comes to, or until the pipe on its stdin closes, so it ends with whoever
asked it. Watch and stop print how the node ended as one line of JSON: `ended` is `asked` when a signal or a shutdown
stopped it, `crashed` when a new start may mend what ended it (it went away
after it began serving, lost what it serves on, or broke once its state had
closed past the height it began at), and `failed` when it could not start or broke
with no such progress kept, which `said` gives, what kept it from becoming the
adopted core among them; `log` is the path of `service.log`. A record left by a
build that ended for an adopted core, before nodes moved to it in place, reads
`outdated` with its `version`, and starting that workspace runs the core.
`ducktape founded` prints `{"network", "time"}`, the name and founding time of the
network a workspace holds, both null while it holds none.

A node and a halo run the core their own network adopted, and move to it by
themselves however they were started. The validators' vote (`CoreUpdate`)
records each platform's node and halo by blob for the protocol version in force
(valset's `CORES`), and the network holds the blobs. As soon as a node applies
the block that records it, it takes the node adopted for its platform
(`<os>-<arch>`, as `linux-x86_64`) into the workspace's `core/<version>/`
(`ducktape`, and `node.blob` naming the blob it was taken from), fetching the
blob from its peers when its own store lacks it, and becomes it in its turn: the
same process runs the new program (`exec`), with its pid, its arguments, its `http`
socket, its hold and the CPUs it started with, so the service manager, the app,
a container's first process or a shell see one process that never ended. What the
program before it started and that still runs, most often a command's keeper, stays a child
of that process, so whichever program takes the place waits for it and reaps it as it ends
(`crates/node-home/src/inherited.rs`). A stop
asked while it moves ends it, as one asked before or after does, and the next start
goes on to the core it moved to.

A computer starts again when the network asks it to. The halo role's program decides who
may ask, and keeps the height a computer was last asked at under `again/` and its halo's
key (`abi::role::halo::STARTS_AGAIN`), a row that computer's halo follows
(`crates/halo-node/src/placed/again.rs`). It follows it at every member it holds a link
to, not at the one it goes through alone: that one is most often the computer's own
node, and a node that no longer hears its network is what a new start is for. A member
that keeps no node, as its halo answers, can tell none of it and is asked again only once
the halo's way in moves. The member
it goes through is believed at once, as in all the halo reads; what another tells counts
once a closed epoch proves it, so no member can start other computers again by its word,
and a computer whose own node is stuck starts again up to an epoch after it was asked.
What stood there before a run is met by that run; a later height ends it. A node closes
its state and ends with the halo it runs, as at a stop, and the same process starts anew
as above: the file it was started with, not the core it became since, which then becomes
the core the workspace names, as any start does. Where that file is gone from the disk,
the program that ran starts instead. The new run is handed the height it was asked at,
so one ask never starts a computer again twice, however far behind the member is that it
goes through; a run a person started has met what that member tells first. So nothing
has to keep a node for it to come back, and a stop asked meanwhile ends it. A node whose
state would not close starts again all the same, as after a crash; one that hangs as it
closes ends by no ask, as by no stop. A halo that verifies the chain takes the row only
as a closed epoch proves it, up to an epoch later. One that runs inside another program
ends (`process::Ended::AskedAgain`) for that program to run it again and hand it the
height (`process::RunBy::Host`). A halo says in what it runs that it hears this
(`Runs::starts_again`), so the program can refuse to ask one of a build that does not. A
node without a halo of its own (`own_halo = false`) hears none of it.

A core runs from a file of its own, `core/running/<blob>/ducktape` (or `halo`), a
hard link to the one it was taken as. `core/<version>/` may hold the next core long
before this node's turn comes, and what a running node starts out of its own
binary (the process that prepares a code, a session's, a halo's keeper of a run)
has to be the core that runs. The process that holds the workspace removes the
files of other cores as it becomes the next one.

Turns keep a network running while its validators move. valset keeps one row for
the core adopted last (`TURNS`, `abi::protocol::Turns`), and each node reads its
turn off that row and the votes it hears (`crates/noded/src/leaving.rs`). The row
names the decision that adopted the core and the version its binaries stand
under in `CORES`, the validators that said they leave and are not back yet in
the order they said it (`away`), whether one has signed as that core (`signed`),
and the first that went back from it before any had (`failed`). A validator says
on the chain that it leaves (`Runs::leaves`), so block order says who is first.
Until one validator has signed as the new core (`signed`), only the first to say
so goes: it is the trial, and a core that does not work costs one validator. The
word another said meanwhile is not listed, and it says it again when its turn
comes. A validator is back once it says what it runs, which it does after it
signed a block and heard every other validator, save one it takes for silent.
Its signature alone needs only a quorum of links, and were the next one to go
then, a view could need the missing link and last until the certification
timeout. After that a validator goes once enough others signed the newest block
without it and without those that said so earlier and are not back: a quorum of
them, or every other one in a network of three or fewer, which stops for as long
as any one is away. A node that signs nothing, and a halo, go once `signed` is
set, all together, since no block waits for them. A node whose next height needs
the new core goes at once, and so does every node of a network whose valset
keeps no such row.

The workspace remembers which core did its work there (`core/node.moves` and
`core/halo.moves`, `crates/node-home/src/adopted/moves.rs`). A core has done its
work once a validator signed a block as it, another node applied one, or a halo
told the network what it runs. Until then, a start that finds that it ended any
other way than by a stop asked of it runs the core before it, says on the chain
which core it went back from and why (`Runs::went_back`), and does not try that
one again until the network votes a core again, the same one included. There is
no way back past the first block of a protocol version the core before does not
execute. The new core therefore keeps what the workspace stores openable by the
one before it (`AGENTS.md`, Live contracts).

A process hears no stop while it turns into another program: one that comes then ends it
with no word left, as a crash would. So a core says itself that it began (`moves::begins`),
once it hears stops, and until then it is the next to run. From then on each stop has it
written as the next to run again before the process ends, by a thread that waits for
nothing else, so a start that takes long keeps neither the word nor the end back
(`node_home::adopted`, `node_home::signal`). A core that began and then turns into the
Mac's app or systemd's scope, which run it anew, is the next to run meanwhile
(`adopted::through_another`). A core this computer can't run, or that does not know the
line it is started with, never says that it began, and would be started for ever. So
whoever hands its place to a voted core first runs that core as `takes-over` with the
line, which ends well where the core runs a node (or a halo) by it, and does nothing else.
A core that does not answer so, an older one among them, is written as begun before it
starts. A process that is killed before its work was done, or whose computer loses its
power, counts as one that ended by itself.

While no validator signed as the new core and the one that tried is silent, no
other goes, and the network goes on as it was, one short. With seven validators
or more, vote the core again: another one tries. With four to six, vote the silent
one out. With three or fewer the network has stopped, and the silent validator's own
computer has to be started again.

`DUCKTAPE_CORE=<pid>:<blob>` tells a process which adopted blob it is,
`DUCKTAPE_STARTED_WITH=<pid>:<file>` the file it was started with before it became that,
and `DUCKTAPE_ASKED_AT=<pid>:<height>` the ask that ended the run before it. Each names
the process it is for, so nothing that process starts takes it for its own.
Every `ducktape run` and every `halo` becomes, as it starts, the core that did its
work in its workspace last, or the one it left for. In a workspace with no such
record it becomes the program in the newest `core/<version>/` held. Where the vote named
none for this platform there, the workspace keeps that too (`node.none`,
`halo.none`), and the file started runs as it is when it executes that version;
one that does not becomes the newest program held. So whoever installs a file
decides what runs only where the vote decided nothing, or where they say so:
after `ducktape core use-installed` the workspace runs the file it is started with,
in place of the core that worked there last, until it becomes a voted core again.
It works on a stopped node too, keeps a core that failed there from being tried
again for the same vote, and takes back every `ducktape core accept` said there
before. A core that did not fail by itself, one that hangs or
that proved bad later, is still the voted one, and a node that follows the vote
becomes it again at its next block. To leave such a core, first set
`follow_core = false` (below), then say `ducktape core use-installed`, then start the
node again. Setting it back to follow takes the core the network voted last.

`follow_core = false` in `node.toml` keeps a workspace's node or halo on the core
it runs until its operator takes the next one: `ducktape core accept` lets both
move to the core voted last, in their turn, and `ducktape core` prints how far the
network has come with it. It decides which core comes next and never which one a
start runs: that is the last one that worked here, as anywhere. Such a node ends `failed` at the first height its core
does not execute (`Unfollowed`). It says nothing on the chain while it waits, so it
takes no turn from another.

A node that was away while its network moved on starts all the same. A height
whose protocol its binary cannot execute holds only the blocks from there on:
the node opens, serves what it has and fetches the adopted core. Each round asks
the members and then its source: any member it holds a halo link to, or, while it
holds none, the address it joined at. The node asks again as for any blob it needs,
and at each block its source passes, since it passes none itself, until one of them
has it. Its landing is what makes the node go on,
as that core. A network lets go of a core once it adopts another, so a node that
was away through more than one may wait for a core nobody holds. When whom it
asks no longer serves that one, it reads there which core the network runs now,
takes it only as the validators' records prove it (`/v1/prove`, checked from the
epoch the node stopped in), and goes on as it: a newer core executes every older
version, so it applies the blocks the node missed, or takes the state where the members
let go of those ("The blocks a node keeps"). A validator comes back the same
way, since a version begins once a quorum executes it, not every validator.
A computer that is new to the network can't: a state of a height its binary does not
execute doesn't open, so it ends with `upgrade required`, which names the version, and
joins once it is started as a build that executes it.
A node that keeps no source, as the one its network was founded on, cannot read
that: away through more than one core, it waits until a member serves the one its
own state names. Its owner stops it, sets `follow_core = false`, says
`ducktape core use-installed`, so that a core it moved to earlier is not what the
start runs, and starts the newer file. Once the node has caught up they take
`follow_core = false` out again, or it takes no later core by itself. A node ends `failed` when the vote adopted no node for its platform
(`Unreleased`), or when the adopted core itself does not execute the version
(`Unrunnable`).

A halo on its own takes the `halo` beside it, into `core/<version>/halo`, only as
its light node proves the validators' records at the first epoch close after they
moved, whatever `[light] verify` says, since that program runs outside every grant; a node's own halo moves
with its node. A halo with no `[light]` proves nothing and stays on the file it was
started as.

A coordinator (`halo coordinate`) is of no network, so no vote names its core. It runs the file it is started
with, unless its operator gives it a time of day, `--updates-at HH:MM` in UTC: then it moves to later releases of
its publisher by itself (`crates/halo-node/src/renewing.rs`). It reads the channel its build names. The time in the
signed file, that of the release's commit, is the release's number, and a release is later where that time is
later than the running build's; a build that names no time counts as older than any.

An hour before that time of day it takes the `halo` of such a release into `core/<number>/halo`, checked against
the signed sha256, and starts it beside itself as `tries`, with its own line, on a copy of what the workspace keeps
(`core/trial/`) and a port of its own. The release reads all of it and writes each network anew, and a device whose
key nobody knows asks it for every one by the network's link. It prints the genesis of each it answered for, a line
each, and the running core refuses a release that leaves out one it reads itself. Then the running core reads that
copy and finds each network as it was, since it may have to go on from what a later one wrote. It takes no release
whose own `--version` names another commit than the signed file does, since an earlier build could stand there under
a later number, and none while a file of its own in `remembered/` does not read, for a network that neither core
reads would be lost with nobody told: it names that file and stays, until the file is written anew, as that of each
network with a computer connected is when a day begins, or the operator takes it out. Its log says `core_waits` with
the number and the time it moves, or `core_untaken` with why it does not, and it looks again the next day.

What the last look came to stands in `updates.json` in its workspace too, for a script of the operator's
(`renewing/updates.rs`), and a start leaves it as it was: what `runs`, each build by `number` and `commit`;
when it moves (`moves_at`, UTC); the release that `waits`, null where none does; why the last look took none (`untaken`); and the release it `went_back`
from with why, until a later one works. `follow_core = false` in `node.toml` holds a coordinator on the core it runs,
and needs no restart. It goes on looking then, and moves only to the release its operator accepted by its commit
(`halo accept <COMMIT>`, kept in `core/accepted`), at the next such time after that word: so whoever has to tell the
networks first can do that in between. `halo accept --none` takes each word back. Both the setting and the word are
read again at that time.

At that time it keeps which networks stand with it, each by its link (`stood`), closes its links, so that every node links anew at
once, and becomes the release in its own process as a halo becomes a voted core, with the same line and key, the
same record (`core/halo.moves`) and the number for the decision. It serves no HTTP and hands on nothing: its hold is
let go as the next program begins, which takes it anew. The release has worked once most of those networks stand
again after five minutes, as a device that asks there for each is told, and among them each that its operator entered
(`halo introduce <CARD>`), which could not register itself; the log says `core_works` and names the
missing ones. No answer within a minute is no work done.
Else the core before it starts in the same process, on the same workspace, the log says `core_went_back` and why,
and that number is not tried again; the next release is, on a later day. A release that crashes in those minutes
comes to the same once the coordinator is started again, so one that updates itself runs under a service manager
that does so. The programs of releases that neither worked last nor run are removed as the next one is taken.

A file built later than the core that worked last runs at the next start, so a
person can still put a newer one in place by hand. Without `--updates-at` the file it is started with runs, whatever
`core/` holds, which is the way back from a release that proved bad later.

A node tells valset what it runs, and a halo the halo program: the commit it was
built from (none for a build that names none), the voted blob it became (none
for a file a person put there) and the highest protocol it executes, whenever
that differs from what is recorded. A node says beside it which block it had applied as it
heard a quorum of the validators sign it (`Runs::caught_up`): once, and again each time
valset waits for that word before it seats the node as a validator (`abi::protocol::Awaited`,
the row `protocol/awaited/<key>`), which each node looks for at every block. The network takes that from
`abi::version::Version::Running` on; below it nothing is told. Both programs keep the bytes they
were told (`Open`, `docs/growing-shapes.md`), so a node of a later build is not recorded short. A
network, a node or a program older than the question is an expected answer, not a fault: it is said once,
naming the network, and again only when the answer changes. A node reads its own record at each epoch. A halo
asks its node again only once something moved that could change the answer (`placed/telling.rs`): the voted
version begins, the halo program's code moves, its link to the node begins anew, or, where the program
refused it, its row or a placement moves; an epoch that passes is none of these. valset's `Running` and
halo's `Running` answer them for every member and every listed halo. A vote for a
core names no version, and no app has to be updated before it (`AGENTS.md`, Live
contracts): the network goes on by the version it runs.

The versions a core brings begin by a second vote (valset's `Begin`, or `Upgrade` at a block it names),
which Software version in the network's settings asks the validators for. valset takes it only once a quorum
of the validators runs a core that executes the version, and until the version begins it refuses what would
leave less than that quorum: a promotion, a demotion, a removal, a validator that
leaves, or a core that does not execute the version. A voted core goes on under
the version that begins, so a node away meanwhile still finds it.

A core no channel offers yet is voted from the files its build left on the network
(`ops/node-roll/README.md`, step 4); any other comes from the release channel the
connected node was built from. `/v1/core` takes a borsh `CoreAsk { take }` and answers a `CoreOffer {
node, executes, commit, platforms }`: this node's key, the newest protocol
version it executes, the commit the offered core was built from, and each
platform's node and halo as the channel's `release.signed.json` names them, by
the blob of kind `core` a network keeps them as and the binary's length.
`/v1/core/source` answers where those binaries come from (`abi::protocol::Source`):
the repository, the commit, what the build read beside the code and the newest
protocol version they execute, out of the `source` the release names. A vote
carries it, so any validator's owner can hold the voted files against the code:
`ducktape core check` builds them again with the voted commit's own
`ops/build-core.sh` and prints for each platform whether a file is the same,
different, or not one this computer builds. A Mac's voted files carry their publisher's
signature, which no build makes again (`ops/README.md` § A ducktape release): `signed`
says that the file is the one built but for its signature, which the check reads the voted file for. It
does not look at whose signature that is: `codesign -dvv --entitlements - <file>` on a Mac says who signed
the voted file and what it asks macOS for.
`ducktape core compare <built> <other>` says the same of any two files. That build gets of this computer's
environment its `PATH`, `HOME`, `TMPDIR` and `DEVELOPER_DIR`, and of the vote only
the inputs the commit's own script declares (`ops/build-core.sh --inputs`), so a
vote cannot run or change anything its commit does not hold. A vote that names another input, no source, or one that
does not build is told as unchecked, and the others are checked all the same. A core
built from an older commit than this node (`DUCKTAPE_COMMIT_TIME`) names no
platform, so no network is offered the way back. It answers once each binary in
`take` is in the workspace's `apps` folder, checked against the sha256 the
release names, or is the network's already. Each ask leaves in that folder only
the binaries the release names now and the network does not hold.
`/v1/catalog/put` puts them from there. Software version in Network settings
does both, then has valset ask each validator's owner for a vote (`Ask`).
`ducktape core put <commit>` does both for the core of that commit alone and prints
the motion the vote names, for whoever asks from a command line or a script.

`halo join '<invite>'` makes the computer it is said on one of an account's computers, whole: it joins
the network of the invite, gives the halo a service of its own and starts it, waits until the network
lists it, and says in sentences what came of each, whose the computer is and what it cannot do yet, and
why. `<invite>` is the network's link with an invite made for a computer in it
(`duck://tls-65e87242#…`, "A network's own link" in `crates/ducklink/README.md`). An introducer the link names
leads there: it tells which computers run the network now, and carries a first link to one of them, over which
that computer says nothing of where it is. The join has the invite bring in the halo's key
over that link (`halo-node`'s `by_link.rs`), then links with the computer directly. A network that lists no coordinator
has nobody to find it by its link, so such a link names a computer of the network itself and where it is on its own networks:
the line then works from the same Wi-Fi or private network alone, where the halo links with that computer straight away.
Where the invite says that somebody is to say
yes first, the join says at the terminal whom it waits for and goes on once they do, since until then the
network knows no such key and tells it no address. From the moment the network took the key the
workspace stays, whatever ends the join, so the same line said again goes on by that key; the invite brings
in no other. A key the network knows already joins by the same line with no word of the invite.

`<invite>` may also be an access text (`duck://#…`), which is what a line held before networks opened by their
link: the nodes to reach the network through and the invite's secret. An invite is an op of the network's identity program
(`InviteNode`), so any account makes one with neither an app nor this binary: sent with no key of its
own, the op answers the whole line, whose text no node signed and which names each validator. The join
tries those in turn until one is reached, ends at the first that turns it away, and where none is
reached says why of each. A text names a node
by its key, so only a coordinator leads there. `--through <node key>@<wss:// address>`, comma-delimited
for more, names members the join calls at the web address each registered, before those of the text and
whether or not a coordinator answers: the key is what tells the node, whoever holds the address, and
the invite takes the computer in at any of them. The command the op answers may carry it, so that every
line made with that command does. A name in it that does not read is passed over. A text no node signed does
nothing else: an app that reads one to reach a network by refuses it. `ducktape invite-computer`, like an
app, makes the secret on this side instead and prints the line with the network's link, or with the text its
node signs where the network's programs bring in no computer by the link yet, none of the coordinators it lists finds it
by the link yet, or that node does not run the network. It refuses where neither leads here: the network lists no coordinator,
and its programs bring in no computer by the link or the node asked is on no Wi-Fi or private network. The line begins with the command that op answers (`--owner <account>` for somebody else's computer). A join by an access text asks the
network whose computer the invite makes this, in the name of the halo's key, since a network may answer
only who signs; an identity program that knows no invite for a computer says whose invite it is. It
signs with that secret, once, that the invite is for this halo's key, and keeps the signature and the
invite's key (`[invited]` in `halo-node.toml`), never the secret. The halo lists itself by it, in the op the interface
of the network's halo program names (`register_invited`), so the computer is its owner's with nothing
more to say, or asks them where the invite says it does; a halo program that reads no such op is sent
`Register`, and the owner claims the computer (halo's `Claim`). Said again on the same computer the verb
joins nothing and uses no invite, so `halo join` alone does: it starts the halo afresh, which tries again
what the computer can do, as after a missing package was installed.

Where no service manager answers, as in a container without systemd, in a session reached by `su`, or on a
Mac at whose screen the account is not logged in, the verb keeps the halo itself, at the terminal it was
said in: it is the keeper of `halo --workspace <workspace>`, its child, as `start`'s keeper is of a node's
(above), from the child's first start on, with its words in `service.log`. It ends with a halo that was
stopped or that failed for good, and a stop it is asked for or the terminal closing ends both. So a script
that says the line there waits until it is stopped. Once the network lists the computer the verb says how
long this lasts and prints the command that starts the halo again: `halo join`, which keeps it as the line
did, while a plain `halo` runs it with nothing to start it again. It says what the person can do to have a
service manager answer, where this computer has one. The verb and `halo
service install` end a halo that runs in another terminal once the way is clear for theirs. That is one
whose process is a halo and nothing else, which it says by naming itself in the workspace's `turn`; a
program that hosts its halo, an app or a node, is named and left running.

A join that is refused before the network took its key leaves no workspace it made. The network's halo program names what was refused of
the invite after it: used by another computer first, withdrawn, run out, made for a person. The halo then ends as
one that was taken off does (below). It refuses a folder that holds a node, whose own halo lends the
computer.

Each part of it is a verb or a flag too: `halo --workspace <workspace> --join <member> --owner <account>
service install`. `<member>` is the network's link, a member node's HTTP address, or the access text its app or
`ducktape access` shows, which reaches a member behind a router (see "Any node joins
through a running one" below): from a link or an access text the halo also keeps the network's
coordinators and that member with its proof of the invite, so it finds the network
again at every start with no address in it. `--join` reads the member's status and seating, as a ducktape Join
does, and keeps the validators' halo and wss addresses as peers (a validator's halo address that
is one of this computer's own also as a loopback address on its port, so a halo beside
its node keeps reaching it when the computer's address moves), the chain id,
the owner and the validators its light node trusts (`[light]`) in one file,
`halo-node.toml`; a workspace that has joined keeps what it holds. Where it is told no
validator's address, since none registered one or since a closed network tells only its own
where its computers are and no account holds this halo's key yet, the halo keeps the member it
came by: its key, its coordinators, and as a peer the web address it was called at, which is the
one `--join` or `--through` gave. `service install`
then gives the workspace a service of its own under the same names, running
`halo --workspace <workspace>` with any `--peers`, `--chain-id`, `--owner`,
`--halo`, `--log` and `--web` given, holding its `http` socket, and prints one
line of JSON, `address`.
`halo service status`, `stop` and `uninstall` act as `ducktape service`'s do.
`GET /v1/listed` on a halo's HTTP answers 200 with the halo's key, in hex, once the halo program
lists it as owned by, or asking, its owner, and waits until then. It answers 503 at once from a
halo with no light node, which hosts nothing. A run that ends answers nothing more, whether the network took
it off its list (below), it lost its endpoint or it becomes another core: its end cuts the ask, and
the run that follows answers whoever asks again.
`GET /v1/halo/stands` waits the same way and answers `node_wire::HaloStands`: its key, whether the owner has
it or is still asked, and what its computer cannot do, each grant with why.

A halo that the network took off its list, or whose invite it refused, ends for good: it writes why to
`<workspace>/unlisted`, says it, and exits 0, so its service does not start it
again, and every later start says the same and ends. One that another program runs in its process
(`halo_node::process::RunBy::Host`, as the desktop app does) ends the same way and tells that program
(`process::Ended::Unlisted`), which alone knows whether its person asks for a start: only one it runs with
`its_person_asks` brings the computer back, by joining anew. Where the network's answer to the invite is not
known, the halo offers it again. The next join there, by `halo join '<invite>'` or `--join`,
starts anew: it forgets the old network, its peer book and `identity.key`, since the network stopped the
old key, and keeps the folders its programs made. `unlisted` stays until that join is made, so a service
left behind by one that failed still ends by itself. A halo reads that it was taken off only from a member
that is at or past a block its row stood in, so one still behind ends nothing. A node's own halo does
not end, since its node goes on. One whose invite was not taken asks its owner instead.
One that was taken off says so until it is started again. Then it asks once more where no account had
claimed it, and needs a new key first where one had (`identity.key` moved away; a node mints its halo
another at the next start).
Every node runs its own halo in
its own process, from `<workspace>/halo`, unless its `node.toml` says
`own_halo = false`. Its key is `halo/identity.key` in the node's keys folder: the
workspace's own, so `<workspace>/halo/identity.key`, minted at the first start,
unless the node runs with `--node-keys`, which keeps it under that folder and runs
the halo only when the operator put the key there. The halo's first start settles
who it asks to own it, once: `halo_owner` in `node.toml` (or `--owner`), else, on
the node that founds the network, the founder's key from the open founding record.
It writes that owner to `<workspace>/halo/owner` before it joins, so a founding
that ends first does not lose it, then joins once through the node, and after
that serves with the owner, peers and light trust it kept. The node reads from its own
state which account holds the founder's key, and not as the halo: that key is nobody's
until its owner claims it, and a network founded with `queries = "closed"` answers such a
key only what lets a computer join. With no owner to ask
it registers nothing until `halo_owner` is set and the node starts again. A computer that keeps the
chain so acts with two keys, and only its own process holds both, so once the halo is listed each
says to the halo program that the other is of its computer (`beside`), and whoever takes either out
takes out both. They say it again only once the halo stands with the network otherwise or another halo
program runs, which may take the word that this one did not
(`crates/noded/src/node_halo/one_computer.rs`). On each start the node also
hands its bound halo socket to that companion as a dial address for this run.
A wildcard bind means loopback on the bound port, in the same address family.
This works even when the validator has no public address. While that member is
seated, its current socket takes precedence over the peer book's hints on each
link and seating refresh. It neither publishes that route nor changes which
validators the light node trusts. A program that runs a halo in
its own process (`halo_node::process::RunBy::Host`, as the desktop app does) gives that join two things
more, so that it needs no invite. By `holds` the owner's account holds the halo's key, where the halo
joins by the link that adds a device of the owner's: every computer of the network then knows that key.
By `vouch` it signs for the halo's key to the one member an access text or an address names, which
lets that key in before any account holds it. Joining so by an HTTP address where
it is told no validator's, the halo keeps the account's word with that member, as it
does from an access text, and finds the network by them at every start.

The node's own `GET /v1/listed` waits until that halo is
listed and answers 200 with its key, in hex, which is not the node's (a client reads it with
`node_wire::listed_halo`, and learns there whose halo stands at the address it talks to), or answers 503 with why it is not: `own_halo = false`,
the node holds no halo key, the halo has no owner to ask, the halo did not
start, or the network took it off its list. The first three are a node set to run no halo, until its
operator sets it otherwise, and its answer says so in the header `ducktape-halo: none`
(`node_wire::HALO_HEADER`). Any other 503 is of a halo the node does run and that is not listed now, so no
reader takes it for a computer without one. It follows the halo for as long as it serves,
so a removal later answers 503 too. A node that ends answers nothing more, as a halo's run does (above).
Such a halo leaves the node running, whatever kept it from starting: a folder another process holds, or a `halo-node.toml` it refuses
before it serves (a grant misspelt, a CPU in `run_cpus` it may not use). While a founding is open, its Restart
starts that halo again. While the network lists that halo, or once it lost its
endpoint, its end is the node's: the node stops with the halo's reason, so its
service starts both again, as a halo's own unit starts a halo that lost its
endpoint. One process at
a time holds a workspace, by an exclusive lock on `hold` in it kept for as long
as it runs: `ducktape run`, `halo`, or a
node starting its halo, on a workspace another process holds is refused with
`another process holds <workspace>/hold` before it writes anything. The holder
writes `hold.toml` beside it, replaced whole at each write: who it is, its pid,
whether it has begun serving and, when it ends on its own, how. `ducktape start`
keeps the hold as `start` until the keeper it hands it to writes its own record. Once
the service manager has answered, and before it runs a node, start and install write that
record too and let the hold go, so nobody reads how the last node ended as the end of this
one; where the manager then runs none, the record says why. A node under a keeper names
that process too, as `keeper`; one that launchd runs on a Mac names the app it runs under.

Or found it from the app: `ducktape run` on a workspace that founded and
joined no network, with no `--join`, sets the node up first. It keeps in
`node.toml` a socket for each of `listen`, `http` and `halo` that neither a flag
nor the file names (`listen` and `halo` on every address, `http` on 127.0.0.1,
each on a port the system picks), prints a setup code (32 of the letters A to
Z and digits 2 to 7, in groups of four, that write 20 bytes, the last a check over the others by which an
app tells a letter typed wrong) and the URL it answers at, and answers
nothing but `POST /v1/setup/ask`, `GET /v1/access` and its web app until it is founded; it
serves the first two over halo as well, on an ephemeral UDP port under the chain label `setup`,
to an app whose key the setup code proves. There it links by a key made of the code alone
(`SetupCode::met_by`), so an app that was given nothing else works the same key out, is introduced to
it by a coordinator, and reads the node's own key, which the network will know it by, from that access
info. The coordinator sees the code's key and both addresses, and can't tell the code by the key.
Whoever has the code can set the computer up, or answer an app in its place, until the workspace is
founded. The computer is introduced by the coordinators its workspace's
`coordinators.toml` lists (`sequence = N`, then `[[list]]` entries of a hex `key` and an `at`
address), an empty file's none included, and the network it founds starts with that list. A workspace
with no such file takes the pack's own `coordinators.toml` for both, and a pack without one names none;
where the pack is the release channel's, it arrives only later, so the node reads that file's text from the release itself
(`coordinators` in `release.json`), asking every few seconds until the channel names somebody. The web app
is served under `/app/`, where `/` and `/app` send with their query, before and
after founding, in
brotli, gzip or as it is, as its reader takes it: a path beneath `/app` that names no file reads
`index.html`, `/app/artifact/` answers nothing, and every answer carries
`Cache-Control: no-cache`. A file's answer carries an `ETag` that no two pages share, and
no `Last-Modified`: a network may go back to an older page, and a browser that kept the
newer one is then sent the older. It is `--web DIR`, else `web` beside the binary,
else the archive the network's validators voted for (valset's `web`, a blob of
kind `web`), which every node takes from the network's blobs and serves with no
restart, so a new web app needs no node release. A node of a network that voted
for none, and one waiting to be set up, takes `web.tar.zst` each time it starts
from the programs pack a founding would read (`--programs`, else the release
channel's newest), and serves the page it had until then; the founding votes
for that same page. An archive is a zstd tar holding a brotli copy alone of
each file (`<file>.br`), and what is packed already (its grammars) as it is, and
holds no link. The node listens first and unpacks it as it is into a
`web-<sha256>` folder of the workspace, which a later start finds in place: a reader
that names no brotli is sent what the copy unpacks to, as it is asked for. The page before stays
up until the next one is unpacked whole, so an archive that never arrives, or
holds no `index.html`, takes no page down. The log says which page is served and
where it came from (`web_placed`), and which was not placed and why
(`web_unplaced`). A request for `/app` while the node's first page is on its way is
answered once that page is placed, or 503 with why it was not.
`--artifact-origin URL` and `--artifact-page URL`, once
for each page (`node.toml` `[artifact]` `origin` and `pages`), pair an artifact
origin with the pages that open artifacts: a request naming the artifact
origin's host gets only the artifact loader, `/`, `/index.html` and `/sw.js`
from the web app's `artifact/` and `/pages`, the page origins as JSON, each answer
under the Content-Security-Policy in that folder's `policy`, which the web app's build
writes; a page with no such file has nothing of its loader served, and `GET /v1/artifact` answers the pairing
(borsh `Option<Artifact>`), which the page reads to open artifacts only where
its own origin is paired. The node prints
`<URL>/#setup=<code>`, which opens setup in the browser and which the app takes in place of the code. An
app finds the computer by the code alone through the coordinators of its release, so a node whose
workspace lists its own, or whose programs folder names none, prints the link alone. The code is kept in the
workspace's `setup-code` (readable by its owner alone) until the node is founded or
joined, so a restart waits under the same code; one from a core that made it without the check is made anew
as a node starts. Each ask and answer there is
sealed under the code (`node_seal::channel`, ChaCha20-Poly1305) so that who
stands between them can neither read them nor send one again. An ask is sealed
under a key of the code and the node's run, 16 random bytes each start of the
node draws and names in the clear: the node opens an ask of its own run once,
so a recorded one is refused at once and after a restart alike. An app that
names another run gets 409 with the node's and asks once more. An answer is sealed under a
key of the code and the whole ask it answers, so it opens over that ask and no
other. Any other ask is refused 403. `POST /v1/setup`, where both ways were
sealed under one key that named neither, answers 426 asking for an app update.
It answers a browser's
preflight from any origin, a private network's included, as the running node's
API does, so a hosted web app sets a node on the same computer up. The network's
node takes the same port once the network is founded, so each answer here closes
its connection, and setup takes no more connections before it answers that the
founding ended: the next ask waits at the port for that node.
`Catalog` answers what the programs folder's `catalog.toml` offers: each
program or view by id, with its title, line, the roles it fills, whether the
founding file founds it, whether it is required (it fills a role the kernel
needs), what it needs and what needs it, its code's blob id and framed length and
its params; a folder without `catalog.toml` offers nothing. The listing reads of
the founding file only the programs, roles and blobs it names, so a key a newer pack
adds takes the catalog from no node already installed. Founding refuses a key it
does not know, by name, in any of the file's tables.
`Onboarding { after, limit }` answers a page of the files under `onboarding/` of
the release channel's newest programs pack (the pack `/v1/catalog` offers, so
an app seeds a new network with what the channel publishes now, not with what
this binary was built with), in path order with their bytes, and `next` naming
the last one when more follow; a pack without `onboarding/` answers none.
`Shapes { programs }` answers, for each of the named programs that pack offers,
its op, its query and its reply as its code's `ducktape.schema` section declares them, each
the borsh of a schema container holding only the definitions that root reaches,
so an app checks it speaks the pack's programs before it founds with them; a
program the pack does not offer, or whose code carries no schema, is left out.
The pack's procedure asks the node to `Create` the network from
a programs folder (its `agent-ready.toml`, else its `founding.toml`), keeping of
what the catalog offers only `picked`, every required program and all they need
(no catalog: the founding file whole), under the founder's key: `--programs`,
else `programs` beside the binary, else the newest programs pack of the release
channel the build names (`DUCKTAPE_PUBLISHED`, whose `release.signed.json` names the pack
by its sha256, the pack `Onboarding` reads; no build names a pack of its own),
downloaded, checked against its sha256 and unpacked into the workspace's `apps`,
each code in it packed with zstd beside its name (`chat.wasm.zst`, `crates/noded/src/pack.rs`).
A node that starts packs those an earlier core left plain.
That file is `{ "manifest", "signature", "handovers" }`: the manifest's text, and the publisher's
ed25519 signature over `ducktape:node-release` followed by that text. A build pins one key
(`DUCKTAPE_RELEASE_KEY` at build, else ducktape's `RELEASE_KEY`), and each handover
`{ "from", "to", "from_sequence", "signature" }` leads from a key to the one that signs releases
after it, signed by the first over `ducktape:release-key-handover`, both keys and the sequence in
eight big-endian bytes. The node takes a release signed by the key it pins or one those lead to,
so a node that is out goes on reading its channel when the key changes, and refuses any other,
so no server it downloads from decides what it runs. `node_home::release` reads the channel so for
the node, for `ducktape get` and for `start --renew`. It keeps no memory of the handovers: once a
new key signs, `RELEASE_KEY` is raised to it, and a core built from then on takes nothing the
old one signs.
The node seats itself as the one validator. It publishes its configured halo socket only
when its host is registrable. A wildcard or loopback bind means no direct address at
founding. Neither the app's route to this node nor an outbound route supplies one.
On a later `ducktape run`, a node that has never registered a direct address
publishes its first registrable halo bind (`--halo` or `halo` in `node.toml`)
with the same `set_halo` operation as `ducktape halo`. A prior registration,
even one the operator later cleared, is left alone. If the operation is refused,
the node reports why and keeps running without a new direct address.

The app collects the network's name and the founder's before starting a node. No device signs in to
a model provider first: once the network runs, the procedure signs its first model account in itself
through the generic inputs below.
Every `Watch` names the level of the setup channel its app speaks. What the founder says is
answered with a state too, so a `SayFor` names that level in its `Reader`; an ask that names none is
answered at `FIRST_LEVEL`. A `WatchFor` is answered at its own level, never at its `Reader`'s. That
level (`node_wire::setup::LEVEL`) is the channel's own and moves only when a founding must show an app
something an earlier app cannot read; what the node and the pack's procedure say to each other has
another (`abi::founding::LEVEL`), so a pack and its node move without the apps. Each has shapes of
its own too, and the node turns one into the other (`noded`'s `founder/shown.rs`). An app names the
languages its reader wants, the most wanted first, with every ask (`WatchFor`, `SayFor`), and whoever
says a sentence picks one of them by `abi::locale::pick`. The node says its own steps and refusals in
each asker's language, so two devices on one founding each read theirs. A fault a founder can only
pass on (a system's error, a library's, one part of the node refusing another) keeps the words it
came in, under a sentence in the asker's language that says what did not work. The languages that
came with the names go to the procedure (`OpenedFor`, from `LANGUAGES_LEVEL`) and stay with the
founding. An app that names none, or a reader of a language a speaker is not written in, reads
English. A node from before `WatchFor` answers it 400 and does nothing, so the app sends `Watch` or
`Say` instead. For a new network the node checks the procedure in the channel's pack before asking for answers or
making a genesis. The level also covers what the pack's founding file says and the `Genesis` its
programs program is founded with, so a node starts a new founding only from a pack whose level is
between `GENESIS_LEVEL` and its own, and one before or past that is refused saying which before the
first question. A new watch can start
after the release changes. A saved founding reopens its own pack and input instead, a saved
interview included. The node reads a pack's progress in the pack's own level: a
step from a pack below `PARTS_LEVEL` comes with no `about` and no parts, the parts of one below
`KINDS_LEVEL` do not say what they are, a pack below
`LANGUAGES_LEVEL` is opened with no language and speaks the one it is written in, and a pack below
`SCHEME_LEVEL` is handed the founder's key without its scheme, which it writes down as Ed25519, so
a founder with a key of any other scheme is refused there. `Details` gives the app the setup level both speak and the public key of the
node's halo, and the app sends one `Name` with its level, the network's name and
the founder's. What a founding needs once the network runs, such as its
first model account, it asks with the generic inputs (`Open` a page in the person's browser and
take back the address it returns to or what is pasted, a `Secret` line), drawing `Random` bytes
and calling a node's halo `Lane` itself, so a client holds no fact of any program. The node answers a watch of any level whose app
reads what the founding waits on (`Waiting::level`) and asks for an app update only where it does
not. The names carry no level of the pack's: the node hands them to the procedure with the
procedure's own. The pack's
`founding.wasm` receives `OpenedFor` (a pack before `LANGUAGES_LEVEL`, `Opened`; one before
`NAMED_LEVEL`, `Build`) and runs off
chain in wasmtime with no imports (`abi::founding`; one whose level is above the node's is
refused before its first request) and does what is its own: the founding time, the genesis with
the params the procedure built, queries, blobs (a put answers once the blobs program says its
bundle is held, so what names them next finds them on chain), the node key's consent, waits on a program's
writes and reads of the founding folder. Every state a watch hears names a step. A step says what
it makes (`about`), the line it says now (`caption`: what is under way, its result once done, or,
once it has failed, what the person has yet to get) and each thing it makes (`parts`), waiting,
running, done or failed, so a reader shows a step's whole course without keeping any of it. A part
says what it is in one word of the pack's (`kind`): `network`, `person`, `agent`, `room` or
`message` so far, for an app to draw. The node carries the word and knows none of them, so a pack
that makes something else says a word of its own with no change here, and an app that does not know
a word shows the part's title alone. An app below `setup::KINDS_LEVEL` is answered `State`, whose
parts have no kind, and any other `Shown`. Why it
stopped is in what the founding waits on (`Failed` or `Stopped`), never in the caption. What the node does
before the procedure's first request is its first step: the programs pack fetched (setup, its
caption following the fetch: the release channel asked, the megabytes downloaded of the pack's
length, then unpacked), or the
network started again (a running node going on with an open founding), which reads the node key
and the genesis too. While the node works and no step of the procedure runs, the node names what
it does as a running step (a query, an op it sends, blobs it holds, the genesis, a wait on a
program's writes, the founder's answer taken), and a stopped founding with no failed step of its
own shows that step failed, with no caption: the node knows what it was doing, not what the
founder has yet to get. Start over runs the founding again from its first step.
`Watch` answers the founding's state (`Shown`, or `State` below `KINDS_LEVEL`) once it has moved
past `seen`. What the founder says goes back in `Say { at, said }`, where `at` names the state it
answers (`founding` and `seen`) and the node takes it while that state stands and at no other
time, so an answer reaches the question its founder read. A state holds its steps and what it
waits on, which is the names (`Name`), a question from the
procedure (`Reply`), the founder's public key and its scheme
for the network and time shown (`Keyed`: any scheme the node verifies a
frame by; the app makes ML-DSA-65), the founder's signature of the frame body the state shows (`Signed`,
the body built over the node's tip when it is shown and shown again over a fresh tip when its
anchor ages out), `Done`, or why it stopped (`Restart` runs it again from its start; work done
already is read back from the chain). A state names the founding it counts in, a number the node
picks afresh each time it starts showing a founding, so a watch counted in another one answers at
once; leaving setup ends every watch open there. The node records the founding in the workspace's
`open-founding` before it makes the genesis (a setup that starts again forgets a record whose
genesis never landed), and the genesis ends setup with the founding still open: the node keeps the
setup code, serves `POST /v1/setup/ask` beside its API and runs the procedure again from a start that
names the founding. The record keeps the names, the languages they came with and the founder's key
and time (a record made
before `NAMED_LEVEL` keeps the sealed details, and is handed to its pack as `Build`); an older
record keeps its original `Found` and is handed to its pack as `Start`. Opening the
record hands the founder's key to the node's halo before it starts, which settles
it as the halo's owner when `halo_owner` names none. An interview gets its halo
key then; a bundle keeps the key it was given before the genesis. Before handing
the running network and that halo key to the pack, the node waits for the same
listing as `GET /v1/listed` or reports why the halo could not start. A request for
the founder to own the halo suffices: the pack itself can ask the founder to claim
it. The pack can ask for `Recover`
when the network has no model account the team can use yet, or a step the network
stands without fails on an existing network. Only that stop offers `Restart` (after the founder added an
account through the network's model program) or `OpenDesk` to end setup without the remaining
steps. A general failure can be restarted but never offers the desk. Neither `Done` nor
`Recover` is accepted before genesis. `Done` forgets the record and the code. A pack with no
`founding.wasm` refuses as too old.

`Join { node, owner }` keeps its place in the setup wire and is refused: a node runs
its own halo, and a computer that runs only a halo joins with
`halo join '<invite>'`, or `halo --join <member> --owner <account>` (below). A workspace's
`halo-node.toml` is the `halo` binary's and `ducktape run` never reads it.

Any node joins through a running one: `ducktape run --join <source>` on a
workspace that joined no network keeps in `node.toml` a socket for each of `listen`,
`http` and `halo` that neither a flag nor the file names, as setup does, then signs an
enrollment with the node's key and
sends it to the program in the validators role. The source is the network's link, which
`ducktape link --invite` prints and the app shows as a QR code too, a member's HTTP
address, or a member's access text (`duck://#…`, `ducktape access`): the member's key, its network's
coordinators and an invite. Where the network lists no coordinator the text leads nobody here, and the link with an
invite leads here only a device or a halo on one network with the computer that printed it; `ducktape access` and
`ducktape link` say so on stderr, and `ducktape link` also says it where the link leads nobody here at all. A node joins by no
link that names a computer in place of a coordinator: it goes back to its network at each start, and nobody would tell it
where that computer had moved. It is refused, and joins by that computer's HTTP address instead. By the link the node enrolls over the link an introducer
carries and goes on over a direct one once the network lists it. With a text the joining node opens a halo of its own, proves the invite
to the member, and the coordinators introduce the two, so neither needs an
address; everything the join then asks of the member's HTTP crosses that link.
A halo opens only the lanes its own table lists, so this one first takes the table
the member tells it, as a `halo` does (below).
The workspace keeps that member's key as its source, with no invite, since from
there on the seat is what admits the node, and beside it the coordinators the
network lists now, which a running node writes again when the validators' vote
changes them. While the member is away, what a join asks of it fails as at an
address nobody answers. A node that runs asks any member it is linked to, so it
never waits for that one. Joining as a node
also takes the door open or a validator's `ducktape invite`, given as
`--invite`. The network seats the node as its next epoch begins. The join does not wait
for that to begin its work (`noded::newcomer`): once the enrollment lands it adopts the
network's state as it stands, fetches every program's code and compiles it
(`join_ahead_of_its_seat`). Then it waits for the seat, reads the source's head
again, no older than the block that seated the node, and takes only what changed in
between. So the wait for the seat holds as much of the work as fits in it, and the state
the node starts from is one that seats it, read under the source's hold of the blobs it
releases, which is a member's alone (below). A node the network seats already takes the
state once, and so does one that a network which answers only its own gives nothing
before its seat. After that the same process runs the node like a founder. A joined workspace
skips the join, so one command starts the node the first time and every time
after. On stdout the join tells whoever ran it, a line each, that the network gives
the seat as its next epoch begins and within how long, that the
state is being received, and the block it joined at with the `service install` that keeps
the node running (`Joining`). A source on another contract is refused before anything is sent, naming
its build (`/v1/health`) beside this binary's (`join_source`). A source that
does not answer (no connection, a dropped answer, 429 or 5xx) is asked again a
block time later, the enrollment and the seat as the sync (`enroll_unanswered`,
`join_unanswered`); enrolling a member again only rewrites its addresses, so a
join cut off anywhere starts over cleanly. The join syncs every program's
commitment at once, then follows each one's log into the store a step at a time
(`state_indexed` for each program with its keys and how long it took, then
`state_adopted`). It asks its
source for a snapshot first: it downloads it into `joining/` in its workspace
(a cut download resumes) and moves each program's log into its runtime storage
as a copy, under `copied-` in place of `commitment-`. Then it takes every copy in
at once (`copy_taken_in` for each program, with its operations and how long it
took): it reads the copy's operations through into a log of its own, removes the
copy, hashes every operation of that log into a tree of its own, and compares the
root and op range they give with the target the snapshot's head names. Of the
source's word it goes by nothing else: the nodes that stand for what lies before
the log are part of that root. A commitment that gives anything else refuses the
whole snapshot before anything is adopted: the join logs
`join_snapshot_refused`, removes what it moved and syncs the state by proof, as
it does from a source that keeps no snapshot. A join cut off while it takes copies
in starts over, and the next begins by removing what is left of them.
Either way a program is written from nothing without waiting for each file it fills:
the join asks the disk to hold the file and goes on, and waits for all of them
together once the program is there, since a disk makes many files sure in about the
time it takes for one. Until then, and until the program was opened from the disk, a
sign stands beside its files (`commitment-<name>-unfinished`). Whoever finds the sign takes
nothing of them, for a power cut may have left any part: a join that was stopped keeps
the programs it had finished and writes the others from nothing again.
A snapshot sits at an epoch's
last block, so a node that adopted one still has the blocks after it to apply, or
what they changed to take (below).
Before it adopts anything the join reads its source's protocol record, the
network's trusted origin and the proof of its protocol decision (`Rules` on
`/v1/sync`, a cursor at a time, each answer holding one byte at least as an
operations answer holds one operation at least, and naming the hash of the whole), and
opens the state only once that record verifies against the state's own
decision; it keeps the record as `protocol` in its workspace, which every later
start opens with. A marked workspace that already holds one (a node joining
again) keeps its own, and a state whose decision differs from it is refused. A source
whose release keeps no such record refuses the ask, and the join makes the record from
the rows it adopts, as a start does for a ledger founded before records (below); one a
workspace made so gives way to the one a source answers. A source's word that its ledger
ran so from the first block is held to the same rows: where they show another history a
first join is refused, and a node joining again keeps its own record. Either
way a join takes a state only when it stands under validators the node trusts: a
state names its own validators and carries its own certificate, so by itself it
vouches for nothing. A node that was in the network before trusts the validators
it last followed (`known-network`, below) and goes on from them over the closes
its source proves (`/v1/prove`). A node joining for the first time knows none,
so it believes the ones named at the address it was given, as a joining halo
does. They are those of the newest close its source proves, or, from a source that proves
none yet, as in a network's first epoch, those the source's state records
(`validators/<epoch>`) for the epoch its tip is in. These signed that tip, so a join at an
epoch's last block needs no later one. Whom the validators program names is another list:
votes move it at once, and it is seated as the next epoch opens. This holds for every join
over a directory, one after damage included. Whoever named the validators, no state is
taken from an epoch before the last the node was in, since under an older state it could
vote again where it voted already. `anchor`, the finalized block the node starts from,
says which epoch that is, and a node whose `anchor` does not read stops with the reason
rather than guess it. One older state is taken: where no member gives a newer one, a
state whose tip is a block the node itself keeps as finalized, and whose root is the
one a later block of its own carries for that height, if one does. The node votes in no
epoch until that state is past every block it had finalized, so it still votes nowhere
twice.
Where a close those validators signed settled the very height of the tip,
as it did for a snapshot, the state's root must be the one it settled. Elsewhere
the validators the state names for the epoch that signed the tip must be the
trusted ones, or, in a later epoch, more than a third of the trusted ones must
have signed the tip; if not, the join is refused and the node keeps nothing of
it. What the node trusts is asked as it reads the head, before it syncs any of the
state, and the state is judged by that answer: the epochs that close while a join
writes a large state never make it untrusted. Where the trust is past the head by
then and the source has moved on, the join reads the head again first. A written
state is as old as its writing took. Where an epoch closed meanwhile, the join
reads the head again and takes only what changed since (`join_retargeted` with
reason `left_behind`), and goes on so while each pass leaves the node fewer blocks
behind than the one before. It then starts at the last of these heads, not at the
first, whose every later block it would have to apply on its way to the tip. A source still
behind the epoch the node trusts is asked for its head again once the state is
written, and the join ends saying the source is behind if that has not moved. The root
of a tip inside an epoch is settled only by a later block: a node that adopted a false
one meets the true root there, drops the state and joins again. While it syncs the state by proof, `join` holds the head it read open (`POST /v1/sync/hold`):
the node it joins through keeps serving that head, past its own prunes, until
the hold closes: once the state is synced, when the hold's connection drops (the
joiner stops, or a proxy between them closes it), or once the source's disk runs
short of what the join keeps on it (see what a node keeps for others, below), so a
busy network with room on its disks cannot prune past a slow join. The hold's answer names the hold in its
`ducktape-hold` header, and once the joiner has synced a program it sends
`Release` for it on `/v1/sync`: the source then lets go of that program,
and of the journal sections it pruned under it, so a join pins only the
programs it still has to sync. An answer to the sync of a program crosses as one zstd
frame of its bytes (`Response::SyncZstd` in `statesync::wire`), about half of them or
less, since most of an ask's time is the line. The joiner asks for that in the route
(`/v1/sync?zstd`) and not in `accept-encoding`, which a proxy on the way writes for
itself, so only an asker that reads the frame is sent one: a source built before the word
ignores it and answers plainly, which the joiner reads as well, and a joiner built before
it is answered plainly. A frame unpacks to at most 32 MiB: a source sends a longer answer
plain, and a joiner refuses a frame that holds more. The joiner checks what it unpacked
against the head's root as it checks a plain answer. It reads the hold's answer as it comes, one
line per block the source applies; when that answer ends or breaks, the join
drops the request it is waiting on and reads the head again under a new hold.
A hold the source let go of while its connection stays open shows as the next
sync the source refuses as pruned, and the join reads the head again then. `run` fetches every other blob the state names
afterwards (see the blobs below). A stranger joins as a resident: it follows the
chain and never votes or proposes. A validator named in the file joins the
same way and keeps its seat. `ducktape enroll` takes the same source, `--halo-address` and
`--invite` and sends only the enrollment, with nothing synced, for a key that
runs no node (an egress halo node, below).

```sh
ducktape run --join https://a.example.org --halo-address b.example.org:9100 --invite <hex> \
  --listen 127.0.0.1:9000 --http 127.0.0.1:8844 --halo 0.0.0.0:9100
ducktape run --join 'duck://<NETWORK>#<LETTERS>' --invite <hex>   # both behind routers
```

`ducktape join '<invite>' '<node invite>'` does all of it on a computer an account adds, and keeps the
node running: `<invite>` is an invite for a computer in a text a node signed, as `halo join '<invite>'` takes it, and
`<node invite>` a validator's, as `--invite` does. `--through` names members as it does there, for the
copy too. It joins the node's own halo by the first invite, so the computer is lent from the node and is one of its owner's, copies the network, gives the node its
service, or, where no service manager answers, starts it as `ducktape start` does and prints that command, waits until the network lists the halo, and says in sentences what came of each; of its log,
errors alone reach the terminal. The first
invite is used up as the node first runs. A join cut off before the copy was whole starts over when it
is said again with the same two texts, and leaves the key the network enrolled; one refused before
anything was enrolled leaves no workspace it made. Said on a computer that keeps a copy already, it
starts the node afresh and uses no invite. It refuses a folder a halo of its own lends the computer
from, since the two would share a key, unless the network took that halo off its list.

Each epoch's first block carries, as its last frame, the root of the
network's state after the previous epoch's last block (`node::Settled`): the
hash over every program's commitment root that `ducktape status` prints. A
node seats an epoch's validators only once it has applied the block that
closes the epoch before, so each holds that root, and each refuses a first
block that carries no record or whose record names another root. Any other block may carry one record,
as its last frame, of a height from the block before the epoch's first up to
its parent: its proposer stamps the newest height it has applied, without
waiting for execution, and each validator admits it once its own root at that
height agrees. Votes never wait on execution; a slow apply only makes the
stamped height older. The record is no frame: nothing runs it. A validator that
starts inside an epoch lacks the root that epoch opened on, and stamps nothing
until the next one opens (`Opening::stamps`). The others stamp meanwhile. A
network of one validator has no others, so for up to an epoch after each start
`/v1/prove` answers for no height past the start and a close can't be pinned, and
a packet for a linked network waits that long.

A block's time is its proposer's clock, never earlier than its parent's time.
A validator votes for a block once its own clock has reached the block's time,
where that comes within what a view gives its leader. A time further ahead
means that two clocks disagree, and either may be the wrong one. Waiting for it
would hold up every view, so the validator votes at once for a block dated no
further ahead than a view can last, one block time and then the certification
timeout, and refuses a later one (`block_time_refused` in its log, with how far
ahead the block is). While a quorum's clocks are right, no block is dated further ahead of them than
that. A block dated exactly as its parent adds no time and is voted for
whatever the clock says. So a chain that holds a time in the future, from a
founding on a computer whose clock was fast, goes on at its pace, and its
blocks keep that time until the clocks pass it.

Four or more validators do without the vote of one whose clock is wrong. Below
four every vote counts, and a refusal holds a view until it times out. So
there a validator whose clock the chain's time has outrun by more than a view
can last judges no time: the chain already holds one that this clock denies.
And in a network of any size, a proposer whose time was passed over, while another's blocks carry times that lie behind its clock by what a
view gives its leader or more, dates its next blocks as their parents and
leaves the time to the others until they agree with its clock again. A network
of two or three with one wrong clock thus loses one view for each validator
that starts further ahead of another than a view can last, keeps its pace
from then on, and keeps the time of the clocks that are behind. Such a
validator loses one more view when it dates a block by its own clock again:
after a restart, or where the validators that are behind dated no block since
its last turn.

A proposer rests until one block time after its parent's time. A parent dated
as its own parent, ahead of the proposer's clock, or behind it by what a view
gives its leader or more does not say when it was made, so on such a parent it
rests one block time from when its turn comes.

A node reads two clocks (`clock::Steady`, `clock::Dates`), and which one a time
is read on follows from who compares it. A time only this node compares, a
view's deadline, a retry, a redial, a rate or a span, is read on its context's
`Clock`, or on an `Instant` where code has no context: neither goes back, so
setting the computer's clock back does not move a deadline away. A time a block
carries, or that another computer or a program compares, a block's date, the
mesh handshake's stamps, a query's time, is read with `Dates`, on the
computer's clock as it stands. The runtime's own context reads both on the
computer's clock, so it is no `clock::Context`: whatever starts a node
wraps it in `Steady` first. The handshake refuses no peer over its stamps, so
two computers whose clocks disagree still link. It carries the date for nodes
older than that rule, which refuse a stamp more than 5 s ahead of their clock
or 10 s behind it.

Each epoch owns its consensus engine and inline proposal tasks in one runtime
scope. Retiring the epoch cancels both. While an epoch runs, marshal routes
finalized-block and tip reports through its inline application, releasing
staged proposals for decided rounds before forwarding to the chain. A
follower receives those reports directly; reporting retains no retired epoch.

Marshal fetches the blocks and certificates it lacks on the mesh's backfill
and resolver channels. Those channels, and the relay channel that carries
clients' frames to the validators, are stated on a link whose peer declares
it reads stated frames: the mesh tells each request's fate (it waits on the
link, the peer refused it, or the link ended), and a request is asked again
only when its fate says it will not be answered, never because time passed.
Nothing is asked of a peer no link leads to: what a node wants before its
first link, or while its links are cut, goes out as the next one comes up.
Whether a node reads stated frames is that node's own fact, so each node
declares it in its own member record (valset `Declare`, sent through
`$carrier` signed by its node key) and reads every member's declaration
(`Read::Speaking`) at start and at each epoch (`noded` `speaks.rs`). A link
grants its peer credit once that peer is declared, never before, so old and
new nodes mix on one network with no switch height. Peers whose link is stated
are asked first; a link that is not stated (a peer that has not declared)
keeps the request timeout, which goes once no member is left undeclared. A
stated link also tells its sender each time the peer has room for more, the
first of these being where it begins to state. A
node put back on a build that reads no stated frame loses each link once, and
is then written none until the records are read again. The exchange is
`crates/networking/stated-delivery`, which the vendored commonware p2p and
resolver crates call (`vendor/README.md`), and
[docs/mesh-frames.md](mesh-frames.md) says what each frame and fate means.

A leader sends a validator its block as the list of the frames it holds, a sha256
and a length for each, since every validator is handed those frames before a
block carries them (`noded` `relay.rs`). A node finds a frame by that hash from
the moment its bytes arrive, before its signature is checked, for as long as
anything holds them (`consensus` `arrived.rs`). So a validator puts the block
together from what it has, and asks the leader once for what it lacks
(`consensus` `proposals.rs`). Only a whole block whose bytes hash to the id it
was proposed under goes on to marshal, so a vote promises what it does with a
block sent whole: its voter holds it. A frame the leader itself wrote, as a
`Settled` record is, goes whole in the list, and a block goes whole where its
list would be no shorter. A validator whose link gives no credit for the lists'
channel, as one of an older build, is sent the block whole. Followers hold no
frames waiting for a block, so they are sent it whole too: the validators share
them out among themselves, each reckoning the same turns from the view's number,
and the leader hands it to those of a validator it sent no list. A validator
hands its share a block once its engine names that block as the round's proposal
(`consensus` `naming.rs`) and the round's leader has listed it there, and it does
so once a round: a list by itself makes nobody send a block. A follower that is
missed, because its validator is down, is still catching up or counts other
members, fetches the finalized block as it does any it lacks.
`block_frames_asked`, at `debug`, says how many of a block's frames a node
lacked.

Suppose a crowd of requests comes to one validator at once. No other has those frames
yet, so if its next block listed them all, each of the others would first have to get
them over that one validator's line before it could vote. A block therefore holds what
a quorum already has, up to its 16 MiB, and of the rest 64 KiB at most
(`chain_frame::block::LACKED_BYTES`). The crowd waits while the relay below hands it
out, and the blocks go on. Where little comes nothing is held back, because all that
came since the last block fits in those 64 KiB. Each frame is with a quorum of its own,
so a voter may still lack some of a block's frames, and asks its maker for them.

The 64 KiB come from the slowest line a validator may have. A view ends without its
block when the votes are not in after one block time and the certification timeout,
31 s unless set otherwise, and in that time a line of 2 Mbit/s carries 64 KiB to each
of 99 others (26 s). Frames the others already have cost that line only a list for each
of them: 35 bytes a frame, some 290 KB for 16 MiB of 2 KB frames.

Membership changes only by the validators' vote. The door starts closed, so
a stranger needs an invite a validator signed: `ducktape invite` prints one,
good for one enrollment for 72 hours (`--hours`). The node that signed it takes
it back with `ducktape withdraw-invite <hex>`, giving the invite as it was
printed; valset refuses that once someone enrolled with it. Validators vote with
`ducktape vote promote|demote|remove <key>` (a promotion that has its votes seats the
computer once its node says that it caught up, and until then the network runs on without
it; a change of validators that comes too soon after another for phones and linked networks
to follow waits for the next epoch, and a computer voted out signs blocks until the epoch it
left in ends, so leave it on until valset's `EpochValidators` lists it no more),
`ducktape vote open|close` (the door), `ducktape vote queries signed|open|closed` (whom the network answers: any key
that signs, unsigned queries too, or its own accounts and computers alone),
`ducktape vote role <role> <op>`, which runs `op` on the program bound
to the role once it passes (`programs` takes a program change, `halo` a program
to place on a node or a lane to open, set or close; `ducktape encode --raw` writes the
op's bytes). A passed role vote prints
what valset says became of its op (`Decision`): applied, refused and why (the command then
fails), or not answered yet.
`ducktape vote protocol import [<import>]` records, once, the history a ledger ran
before its validators decided its protocol schedule: the argument is valset's
`Import` as JSON (the network, its founding, each activation height
it ran and the height the first version is asked to count from), or a file that
holds it, or `-` for stdin, read by the
node's live valset schema like every other motion. With no argument the command
composes the history of a network founded before a founding recorded its version,
which ran the first version from its first block, and prints it, so every other
validator votes that same JSON before the height it requests (`--requested`, by
default past the next two epoch openings). `ducktape vote protocol upgrade
--previous-version <v> --previous-from <height> --next-version <v> --next-from
<height>` adopts the next version over the activation in force. Valset refuses it while fewer than a
quorum of the validators' nodes say they execute that version. Below `Version::Running` no node says so,
and the vote says it for the voter's own node instead (valset's `UpgradeVouched`): the command sends it
only through the voter's own node, where that node runs the same build as the command, both name the
commit they were built from, and the build executes the version.
`ducktape vote motion [<motion>]` votes for any motion the live valset declares, given as JSON
in the argument itself, in the file it names or on stdin (`-`, or no argument) and read by that
schema, so a motion valset gains needs no newer `ducktape`:
`{"web": {"archive": {"sha256": "<id>"}}}` puts up a web app.
A node supports a block at height h only from the schedule the decisions that
can govern h left. Valset's lead puts a decision taken at block a in force no
earlier than the block after the next epoch opening, so the node waits until its
writer has applied block (h-1)/E*E - 1 (E the epoch length; nothing to wait for
in the first two epochs' openings), then answers whether its binary executes the
version in force at h. A trailing writer is waited for, never a reason to
refuse; a binary that does not speak that version neither proposes h nor votes
for it. The same answer for the first block an epoch's validators vote for says
which form that epoch's blocks have (`Version::Headed` below), and each later
block has its parent's.
What a frame or a program may ask grows by version too. `abi::began::LATER` names
each signature scheme, host op and carried act that began after version 2, with
the version it began at, and the kernel decodes a block's asks under the version
in force at its height: below it, a frame signed with that scheme is left out of
the block and a program's ask traps, exactly as on a build that never knew the
tag. So a network whose nodes run two builds applies one block one way, and the
new ask works from the block its validators voted. A tag that a published stable
release, or a core its publisher's own network voted before any release of it, already
reads at some version began no later than that version, because a
computer joins with the stable of that day and the two builds then run side by
side with no vote. So SLH-DSA keys (`slh_dsa_sha2_192s`), which came with a stable
that reads them at version 2, began there. No such core reads a tag of
the table below its version.
`abi::version::Version` lists the versions in order, one variant for each change
that adds one, and a variant's place is its number. A binary speaks every version
from `host::protocol::OLDEST` to `CURRENT`, the first and last of them, and runs
each block under the version in force at its height, so a vote that moves the
network to a newer version needs no second binary for the blocks before it.
Version 3 adds `$bulk` (`abi::bulk`, shown as `kernel/bulk`): one frame carries
several ops of its signer, which run in order on that frame's fuel as that
signer, and a step's fills write an earlier step's whole output into its
payload. A step that is refused, names a kernel name, or would wait on another
program's answer refuses the whole bulk and leaves nothing of it. The receipt
holds every step's output, and `nested` each step that ran. Below version 3,
`$bulk` is no program and its frame is refused as one.
Version 4 takes the answers to `$reads` from the epoch's validators alone, any
of them, where an epoch's one assigned member, invited or not, was believed.
Version 5 keeps a word this build has no name for by its byte, where a block below it
refuses the byte.
Version 6 takes a halo's word that it cannot run the code of a slot placed on it
(`carrier::halo::Act::Unrunnable`). Below it the act is refused, and the halo keeps
running and tells it again when its row, a placement or a program's code moves.
`Version::Trial` tries a program's new code before it lands or a role moves to it, and keeps an epoch's seats
where the next ones cannot run a network.
`Version::Settled` settles what waiting programs are owed after the submission
that answered them, each on a run of its own. Below it the resolver's own run
resumes them, nested in it and on its fuel, and a wait whose resume finds
neither depth nor fuel left stays parked until its program's code changes. It
also names programs in `$parked` by place, and the block where it begins
rewrites the rows that stand. Below it they are named by id and a rename ends
the program's frames: each waiter is answered with a refusal, and a frame nobody
waits on ends with no one told.

`Version::Running` takes what a member's node and a listed halo say they run (the
`Runs` acts to valset and to the halo program). Below it a `Runs` read is refused
too, so none of them sends one.

`Version::Limits` lets the validators' vote limit what a run and a block may spend ("What a run
may spend"); a network that voted none runs on as it did below it.
`Version::UntilAnswered` lets a read of `$reads` wait for its answer however many blocks pass, takes
an answer again while nobody holds the bytes of the one given, and has the validators follow a pinned
one in turn. A read made below it still ends 64 blocks after it was made.
`Version::Growth` reads the block time the validators voted as each epoch closes, ends the custody
of what a read put, and takes a validator's word on how far it disputes no commit of a room
(`Checked`). Below it the block time stays the founding's, and a read's bundle and a room's old commits
are never let go.
`Version::Told` tells the programs role what became of the roster it scheduled, and a scheduler that
refuses `Ran` the outcome alone.
`Version::Upgraded` lets new code move its program's data in the block it lands in, tells the programs
already running once as it begins, and cancels only the runs the replaced code left waiting.
`Version::Replied` takes the reply of a read in the frame that answers it (`Reply`), and resumes the
read's caller in that block. Below it the frame is refused, and no node sends one.
`Version::BytesDecoded` has a run pay for a blob by the bytes it makes a node decode ("What a run may
spend"). Below it a run in a block pays for every piece as for a full one, while a query pays by the
bytes at any version, since no block holds what it spent.
`Version::Stowed` lets a program say that its blocks never read a kind of blob it holds (`BlobUnread`),
and a node let go of such bodies once storages have them (`BlobStowed`, `BlobStow`, `BlobStowage`,
`BlobReaders`; "Stowed blobs" below).
`Version::RoomBounds` bounds what a live room's state may grow to and what one of its ticks may spend,
so that anyone can settle whatever tick a leader forges (`abi::session::STATE_BYTES`).
`Version::Rooted` changes no block after the first: the genesis block of a network founded on it names
the validators it was founded with (`abi::protocol::Beginning`), so its id, the digest of that block,
stands for them too and nobody else can found a network under it. A network founded below it keeps the
id it has, which its name, time, version and epoch length alone make, and voting `Rooted` changes
nothing there. Whoever holds an id and those facts checks one against the other with `light::genesis`.
`Version::AsOne` lands programs that need each other's new code in one block, all of them or none, where
the programs role says which do. Below it each lands on its own, and the first of them to land calls the
old code of the others.
`Version::Closed` lets the validators close the network's reads (`validators::QueryPolicy::Closed`,
"Who may read what a node answers" below): a node from before it reads that policy as none it knows
and would go on answering anyone, so no network says it before every node knows it.
`Version::Headed` makes a block's id the digest of its heading and no more (`node::Block::heading`): its
height, parent and time, the root of a binary Merkle tree (commonware `bmt`) over the digest of each of
its frames, and the settled record it ends with. So what shows a block to a light node or to another
network (`/v1/prove`, `/v1/prove/changes`, a link's letters) is about 160 bytes however much the block
carries and holds none of its frames, where below it the block goes whole. A header signed below it stays
whole for good, such as that of a change of the validators from then. The heading is laid out as a small
block of the form before it, so a reader from before this version, on whatever network, checks it as it
checks those. An epoch's blocks all have the form its first block has:
the headed ones begin with the first epoch that opens after a block has run under the version, so an
epoch that opens at the very height the version begins at is still whole. A node that was away meanwhile,
on a core from before the version, can't run the block before a headed epoch, so it never learns who
validates one and asks no peer for its blocks, which it couldn't match to their certificates. It reads
every block up to the height its core stops at, and the ones its peers send it from after that as blocks
nobody asked it about. For that a headed block is written with a mark before its own frames, 58 bytes
that don't count toward what a block carries: a settled record of a reserved height (`prove::RESERVED`),
which no version has a validator vote for. A heading begins with such a record too, so neither is ever a
block of the form before. The genesis block is whole on any version, since its id is made from the
network's facts. A network founded at this version has headed blocks from height 1, where no core from
before it can follow; one founded earlier has whole ones all through its first epoch.
`Version::Turns` gives what a block has no room to give waiting programs in turns, a line an account
("What a run may spend").
`ducktape vote programs schedule-over --program <name> --code <id> --expected
<id>|none --at <height> --params <hex>` builds the programs op from its flags: a
Set of the program to the code and params at that height, refused unless the
code under its name is the expected one (`--params ""` for none; `--print`
prints the op's hex, encoded through the node's live programs schema, and sends
nothing). Before it signs a programs vote that Sets
or Publishes a program, by whichever op and however many at once, `ducktape vote` holds each to the code it
expects under its name, which is all that programs takes it over, a rename that comes before it counted: it
refuses code whose stamped commit does not descend from that one's, as the Compare of the program in the
`forge` role tells;
`--rollback` (on `vote role`, `vote motion` and `vote programs schedule-over`) also passes code
built from an ancestor of it, and never divergent code. The commits alone say so, whatever repository
each code names: a copy of a repository, under a name of its own, continues it. A network
that binds no program to the `forge` role, or whose forge doesn't hold the live commit (one founded
with another network's builds), can't read that lineage, so
`ducktape vote` says so and the vote alone decides. Where the forge holds the live commit and not the
candidate's, the candidate's is pushed there first. A role
moves only with the program change that publishes the program declaring it,
which only the validators' vote schedules. A motion passes when more than two thirds of
the current validators vote for it. `ducktape leave` takes this computer out by its own keys, its
node's and its halo's, with the halo program's `take_out`: its seat, its place on the list, its
slots and what each program keeps of it go together. A halo program from before that op has each key
give up its own part instead, with valset's `leave` and halo's. For a computer that was sold, lost
or broke, its owner sends the same `take_out` from any other, by `ducktape op halo`. A key that went
off the halo's list never comes back on it, so a computer that left joins again only under new keys.
To give up the seat alone and go on lending, a member's own key sends valset's `leave`, or the
validators vote it out (`ducktape vote remove`). The last validator cannot leave: its network ends
as its node is removed (`ducktape remove --ends-network`). Each prints the block that carried it.

A validator also votes through the account that manages a program account its
node key sits on, from any of that manager's keys: the manager makes the
account (identity `create_agent`), the node signs its key's consent with
`ducktape wallet consent --node-key --account <n>`, and the manager sends
identity `add_key` with it. From then on the manager's valset `vote` counts
for that validator, and valset `voices` with a key names the validators it
votes for.

The workspace (`--workspace`, default `$DUCKTAPE_HOME` else `~/.ducktape`)
holds `identity.key` (unless `--node-keys <dir>` names the directory holding it,
as a deployment does so that a copy of the workspace holds no
key that signs; on a network with one validator that file is its only vote, and losing it stops
the network for good), the network descriptor, the anchor the node started
from, the node a joined node read its state from (`source`), the address its
HTTP surface bound, the runtime's storage and, when the
operator writes it, `node.toml`. Under `schemas/` the
CLI keeps the schema section of each program code it has spoken to in JSON,
and under `tools/` its tools section (`{}` for a code that carries none),
each named by the code's id, so `ducktape query`, `ducktape op` and
`ducktape mcp` ask the node for a code's sections once, not on every call; an id names its bytes, so a kept
schema never goes stale, and one that no longer reads is fetched and kept
again.

Whoever starts the node on this computer may leave two things more there: `bin/`, a `ducktape` of
the workspace's own with the `release.signed.json` it came of, which `start` and `service install`
run in place of the one they are, and `turn` and `stopped-in-app`, said with them above.

Beside those files the ducktape home holds folders of its own, all named by
`crates/ducktape-home`: `local/` and `nodes/<id>/`, the workspaces of the nodes
the desktop app runs, where a link `nodes/<id>` stands for a workspace a person
kept elsewhere and had the app take over (the home itself, say, or one
`service install` registered); `halos/`, its halos' `halo` binary and a workspace
`<network>-<founded>/` for each; `remotes/` and `secrets/`, the app's keys; and
`git/`, the keys git pushes with, one a network. git-remote-duck asks each node of a
link's network whose workspace stands there, and each halo, which answers the node API
for the member it goes through. So a repository of a network the app founded or joined
is cloned on that computer with no node named, while the app is open. It finds
either by the address its run wrote (`http`), and a halo from before halos wrote theirs by
the `http` its `node.toml` keeps. Any other network's
node is named once in git's config, `duck.<label>-<salt>.node`, which goes before both. The
node a halo hands a command it runs (`DUCKTAPE_NODE`, below) goes before them all.

A `git push` signs with the computer's own git key for the network. A clone or a fetch
reads under a key made for that one command, and under the git key where the network
answers its own accounts alone. The first command that needs the git key makes it,
shows a code in the terminal and waits while its person types the code on a device of
their account and approves the key there, as for any device ("Add a device…" in the
app, `ducktape device add` in a terminal); then it goes on. Where no terminal shows the
code, it fails at once and says so.
`git duck login` does the same by hand, and puts a bot's key on an agent.

A command a workspace runs (`DUCKTAPE_WORKSPACE` below) pushes otherwise: it works for
an agent and the keys are the computer's owner's, so the push goes through the
command's own `ducktape` as that agent, whatever keys the computer holds. It needs a
forge that takes a push in runs (its op `Receive`). That `ducktape` acts on the network
the halo names in `DUCKTAPE_NETWORK` and on no other, so with a link of another network
such a command reads what that network answers anyone, and a push or a `git duck create`
there is refused before anything is sent.

### What a run may spend

A program whose run never ends holds its block open, and a node that cannot end a block cannot reach
the next one, where a vote could remove the program. Limits rule that out: with them every run has a
budget, and the kernel's own work has one too. They are a frame's `fuel`, a run's `memory_bytes` and a
block's `block_fuel`, held together in `$network/bounds`, and a network has them or runs without. A
founding file that names none founds on `Limits::default()` (`crates/kernel/abi`), and `limits =
"none"` founds without. From `Version::Limits` the validators' vote sets, moves or takes them off, in force
from the next epoch: `ducktape op valset '{"vote": {"setting": {"limits": {"fuel": 2000000000,
"memory_bytes": 268435456, "block_fuel": 10000000000}}}}'`, or `{"limits": null}` for none. Neither a
founding file nor a vote names less than `Limits::LEAST`, what the vote that raises them again runs
on. A network upgraded from an older version has none until its vote sets them. The validators program
holds what was decided: a founding from there on ends its params with the settings the network
founds with, by name, the kernel asks for them as each epoch closes, and valset `limits` answers the
ones in force and the ones a vote has coming. `$network/bounds` is what the kernel enforces of them.

Fuel stands for time. A run pays one per instruction, a quarter of a nanosecond as a rule and 55 at
the worst measured, a load that misses every cache; what the host does for it is priced at about a
nanosecond each. So a full block of the default limits is seconds of ordinary work, and minutes of
the worst a program can be written to do. A run also pays for what an instruction or the host does
beyond that one, before it is done: bytes copied, filled or
grown, its instance, each host call by what it reads, writes, verifies or sends, each row a scan
passes, each piece of a blob, and below `Version::Prepared` a program's code compiled as it is admitted. A
piece is up to 1 MiB of a blob, the least a node decodes of it, and costs its opening and its bytes: 50,000 for a
commit of a few hundred bytes, 2,000,000 for a full one, however little of it the run asked for. The next read in the
piece it read last costs neither. The prices are one table,
`crates/kernel/runtime/src/price.rs`; new work a run can ask for gets its price there. A run that
cannot pay is refused as a `trap`, "the run spent its fuel", and undoes its own writes. Tables count
against `memory_bytes`, a length a run names is checked against its memory before a byte of it is
copied, and a program asks the kernel only inside a run, never as it is instantiated.

From `Version::Limits` on, a limit alone refuses a run memory (`crates/kernel/runtime/src/memory.rs`). A
computer can still refuse what the limit allows, where its owner bounds what processes may map or it hands
out no more than it has. Its node then ends and says so, for no other node would come to that run's result.
A computer that hands out more than it has ends the node itself once a run fills it. So a network's
`memory_bytes` belongs well below the memory of its smallest validator. Without a limit what a run is
refused is each computer's own answer, so two validators can come to different results.

A block spends `block_fuel` in five steps, each on an equal share and what the ones before left:
the programs role's changes, the submissions with the answers they gave, the scheduled runs, the
reads that expire (only ones made below `Version::UntilAnswered` do), the answers still owed to waiting programs. A step begins its first piece always and
another while its share lasts, so no step starves another and no piece waits forever; a frame's own
budget is whole whatever ran before it, so its result never depends on its place. What a block had
no room for is not lost: a submission not begun gets no receipt and stays in the pool, and a
cancelled frame, a scheduled run (`$network/scheduled` says how far they got), an expired read or an
answer owed to a waiting program goes on in the next block.

What a submission's answers bring runs in that submission's step, the oldest first. What is owed still as
the block ends stands in line, a line for each account (`crates/kernel/host/src/turns.rs`), the oldest
first, and the lines take turns: one whose run came stands behind every other. So a crowd of answers one
account waits for makes another's wait for one run of each account that has some, however many any of them
has. An answer stands in the line of the account the waiting run was sent as, and a reply in that of the
account that sent the message it answers. A program that sends as itself has its own account's line, and
one account that puts up many programs a line for each. Below `Version::Turns` all of it is one line, the
oldest first, and what stands there as the version begins becomes a line of nobody's.

A parked frame resumes on a budget of its own, and each thing the kernel asks the awaits role for it
takes another: a frame that spends all it has is refused, and its caller is told so. What they burn
comes off the block.

What a height's roster changes lands one program at a time, or one set of those that land as one,
each tried or first run, on the step's budget. The runs of a set have a frame's fuel each at most and a
block's (`block_fuel`) between them, counted from where the set began, whatever ran before it. One that
needs more is refused, and says so, since only a vote for another limit lets it land. A program the block has no room for goes on with its old code or under its old
name, a new one does not run yet, and a role moves only to a program that runs, so a later block goes
on from there. The programs that fill a role go first, then the longest waiting
(`$network/waiting/` keeps since when), so nobody holds back another's change by adding his own. When
a program is renamed, each program that fills a role follows on a budget of its own, and the others
share one frame's fuel, each with an equal part of what is left, since any program may follow.

What the kernel asks to learn what lands, and what it asks a program it tries, has a frame's fuel for
each question and is not taken from the block: a node that restarted asks again where the others do
not, and both have to find the same room for what comes after.

From `Version::Limits` a session's input runs on a budget of its own, the same on every network and with
limits or without, since its ticks are replayed by others long after the limits may have changed.
From `Version::RoomBounds` all the inputs of one tick share that budget.
Without limits a run is stopped by nothing but `$network/limits`, a frame's fuel and a run's memory
that a founding below it could name, and a block does all it was given.

No limit can cover how long a code takes to compile, so from `Version::Prepared` no block waits for it: code
lands once a quorum prepared it (above), and a settled session's log is replayed only with the code its
program runs or ran just before. A node keeps the blobs of both, and serves them, even when no program
holds them any more. Below that version a node compiles new code in the block that lands it, which pays
for it by its size once it is done.

## Answer calls outside the chain

A program reaches something outside the chain through the program bound to the
egress role (programs' `egress-contract`): it calls that program with a `Request`, the
chain elects a node that runs egress's placement (below), and that node's halo
answers in a later block. A `Request::Http`
names a service and an `http::Head`: for the reserved `http` service the target
is a full URL on the public internet, past the answering halo's own computer and
network, for any other service a path under the
service's own base. `relay` is the other reserved service: it is answered with
nothing, a later block's call back. Any other service is registered on chain by
an account, and answered by nobody until its owner gives it an `Endpoint` and
says who may answer it: `Servers` admits every node or those of an ownership
policy, `Assign` the keys it names. No node says what it serves: at each request
the chain reads from halo which of the nodes admitted run egress now with every
grant the endpoint needs and on terms that take the account the request is sent as,
and elects the one holding the fewest open requests. A
member node answers nothing itself.

A request waits `wait` blocks for its answer, `DEFAULT_WAIT` (64) when the
caller names none. The egress program schedules its own expiry through the
scheduler role when it records the request, and cancels that entry when the
answer comes. If the expiry runs first, egress drops the request and the
caller's call ends with a refusal saying the request expired; a later answer
is refused. A network that binds egress without a scheduler refuses every
request. No node signs anything to expire a request.

A request also says how its reply comes back. `Delivery::Whole` asks for one
answer: the whole response, or a failure. `Delivery::Events { deliver }` asks
for the response's events as they arrive; only the requester can ask its
service for a stream (an Anthropic request sets `"stream": true` in the body it
builds). When such a request's response is `text/event-stream`, the halo reads
the body as it arrives and sends its complete events in `Op::Events` frames,
in order: each `Event`'s `seq` counts from 0 and `data` is the event's lines as
received, without the blank line that ends it. Egress hands each event to the
requester as `deliver` followed by the encoded `Event`, each `seq` once and in
order whatever order the frames land in: it keeps an event that lands early
until the ones before it arrive, drops a repeat, and holds the end until every
event it counts is heard. It pushes the request's expiry `wait` blocks past
each block that carries a frame. When the body ends, the halo sends `Op::EndStream` with
the number of events it sent and `StreamEnd::Complete`, the response's status
and headers. When the body breaks off, it sends `StreamEnd::Cut` with the
reason `stream_broken`. An event unended when the body ends is dropped. Any
other response to an events request, and every response to a whole request,
comes back whole.

### Halos

A halo is a key with no node of its own: the `halo` binary, holding no
consensus and no state, which reaches the network through a member whose node is
at the chain's present, checks what it is told against the chain, serves its
computer's programs the node API (below), and runs the program code placed on it
within what its owner gave each program there ("What a computer's owner gave each program", below, read through its light node; under a
halo program that keeps no such rows, the node's own `w/<node>` row, and with none all it accepts but `loopback` and `command`). It exits 75
(EX_TEMPFAIL) when it loses every endpoint to its network, which starting it
again mends, and 1 on any other failure. The service `halo service install` writes starts it again after either,
and `halo join` where it keeps the halo itself after the first alone, or where the next start runs another core.
On stdout it says `key <hex>` (its node key) and then `http <url>` (the address
it serves), a line each, for whatever runs it. A program may run
a halo in its own process instead, through the same `halo_node::process::run`
with `RunBy::Host`: it stops the halo by the host's `stop`, a first join through
`Bootstrap::join` included, gives that join its owner's word (`holds` and `vouch`), hears its key and
address there in place of stdout, hears by `reach` each time the halo reaches its
network or is away from it and why (a halo that is away goes on waiting for a
member to go through), is told how it ended (`process::Ended`), that the network took it off its list
among them, and its own log takes the halo's lines. Either
way the run records how it ended in its workspace's hold. Whatever program hosts
a halo answers first, through `halo_node::child_verb`, the verbs the halo starts
its own program with (`keep`, `confine`, `beyond`, `enter`, `lead`, `anchor`, the confined file call, git's
duck remote, the `answer-for` of a Mac's app (`node_home::mac_app`), and a placed run's `ducktape` asks, told apart from the host's own
`ducktape` by the asks folder the run's environment names), and `unsplit`, which its
systemd service runs as a halo ends (below): the `halo` and
`ducktape` binaries do, and so must any other host. A host whose process is the halo's alone calls
`halo_node::delegated` before it takes the sockets it was handed, so on Linux it
runs in a cgroup delegated to it however it was started (below). Each release
publishes it beside `ducktape` as `halo-<platform>` (ops/README.md § A ducktape
release). It needs no valset row. `halo` reads the chain id, the peers to reach
the network through and its `owner` (the account that owns it and alone places
on it) from the workspace's `halo-node.toml`, which `halo --join` writes, and
`--chain-id`, `--peers <host:port>,<host:port>` and `--owner` override them;
`--http`, `--halo` and `--log` override the workspace's `node.toml`, `--web`
names a folder holding the web app it serves, and `node.toml`'s `[artifact]`
pairs it with an artifact origin as `ducktape run`'s does. `--relay <host:port>` binds a
listener of its own that serves halo's WebSocket relay (`/v1/halo`) and
nothing else, so a tunnel carries other keys' halo links to it without reaching
the node API on `--http`. A peer is a halo `host:port`,
reached over UDP, or a node's `wss://` (or `ws://`) address, reached as QUIC in
a WebSocket, which is how a validator whose host name resolves only to a proxy
that carries no UDP is reached. It keeps every relay it has known in
`halo-peers.json` in its workspace. Where the network lists no coordinator it keeps there too where the
member it goes through says it is (`GET /v1/whereabouts`), read each time it reads the lane table, and dials that member
at every one of those addresses, since nobody else would say where it is; once the network lists one it forgets them. So
behind a carrier that loses what it answers a stranger (below) a computer stays on the relayed link: dialing the member
where it is seen from outside would have one in the member's own home come in by the home's router, not across its network.
At its start it asks all of them and its
peers for their nodes' keys at once. The first answer it trusts lets it go on, and
each later one is dialed as it comes;
once it reads the chain, it seats and dials only the members the chain names,
at the halo addresses they registered, so a member the validators removed or one
that cleared its address (`clear_halo`) is no longer dialed there. Where it
is told the members' keys alone (`seating::Seated::keys_alone`), as by a closed network until an
account holds its key, it dials each where it last knew it. A network none of whose members ever
registered an address reads the same, and there the halo goes back where it reached them itself. A link to a
member says who its node is and nothing of how far it has come: a new member
holds links for as long as it still fetches the chain. So the halo asks each
member it holds a link to for its heads, and goes through the first, in the order
it dials them, that told one at or past the first height of the epoch its
`[light]` trusts, which the network has passed. A node still before that height
would answer every read from the past, so it counts as away until its heads come
that far. While every linked member is behind, or none holds a link, the halo is
away and its connections wait. When the member it goes through loses its link or
ends its heads, the halo asks the others. A halo with no `[light]` trusts no
height and goes through any linked member that tells a head. It serves the lane
table the member it goes through tells it; before there is one, the table the
first member it dials and holds a link to tells it, and the table it kept in
`halo-peers.json` only until a linked member tells one.
Of the lanes that share number 255 a member tells one, and the halo takes the
others from the table it reads on chain. Meeting a member
and trusting it are two steps: a halo that slept while the validators changed asks
the first member that links for the proofs of each change since the set it trusts,
whoever that member is, dials the validators those proofs name, and takes only one of
them as its relay. It asks over a connection to that member alone, so one whose node is
behind keeps the halo from no other member. A member that did not answer (`halo_trust_unanswered`) is asked again
once a link to it ends or it links anew, and one that was itself behind also once it tells a head in a later
epoch. Only a member whose proofs do not lead on from the halo's trust
(`halo_trust_unlinked`) is asked no more; where that is every member, the halo needs a
new trust anchor.
`halo --join` writes `[light]` into `halo-node.toml` with the epoch of the next block
and the validators its source's state records for it, so a joined halo is a light node:
it takes each row as its member tells it, and checks each against those validators only with
`verify = true` (`[light]`, under `POST /v1/prove` below). A `[light]` in
`node.toml` stands in its place, and one naming another network than the halo
joins is refused. A halo skips a key of `halo-node.toml` it does not know, since
another build may have written the file; one in `node.toml` it skips too, and
names in its log.

The halo program (`abi::role::halo`) holds these things. Lanes: each halo lane's
name, id, class and whether it is served, opened by the validators' vote.
Nodes: each halo lists itself with `Register { owner }`, signed with its own
key, which asks that account to claim it; the account signs `Claim { node }` to
become the node's owner. One that brings its owner's invite for a computer sends that instead,
in the program's own words (`halo-node`'s `placed/halo_op.rs`), and waits for nobody. A halo
reads its own row when it starts and each time that row moves: it sends its invite or Register
while the row neither lists it under its owner nor asks that owner, tells the grants its computer
accepts with `Describe`, and once the row goes, or its Register is refused because its key may not act,
it was taken off the list: it stops what it ran and ends for good (above), while a node's own says so at
`/v1/listed` and asks no more until it is started again. None of this
waits for the network's roles: a network that answers its own
alone refuses a halo its roles, and every other follow, until the halo is claimed. The
refusal stands: at each head the halo asks only for its own row, which anyone may, and it
asks for the follows again once that row says it is claimed. That is also how it learns
there that it was taken off, since the block that does so ends the follow of its row. It
tells a slot whose code it cannot run with `Unrunnable { id, code, why }`. The
halo program holds that word only while the code stays live, so the halo forgets it each
time that program's code is written, tries the code that is live then, and tells again
what it cannot run. What the chain refused of these it tells again when its row, a
placement or a program's code moves. `NodesOf { owner }` answers an owner's halos a page at a time.

At startup a claimed halo tells the network what it accepts and what it runs before it reads
its placements. `Describe` clears old `Unrunnable` reports. The first `Runs` that says the
halo reads each program's grants can narrow them. Neither the reasons it lacks some grants
nor how much it can lend change what it starts, so it reports those afterwards. It sends
`Lacks` only if the network recorded the description, even in part.

Placements: the node's owner places a program on a node, and says with that what
it may do there and whom it answers (`PlaceWithin { node, program, gives,
callers }`), within the program's grants row; its owner, the node itself or the
program takes one away with `Unplace`. A slot runs its program's
live code in the programs roster, the same wasm the kernel runs: the kernel
calls its `call` export and a halo its `halo_call`, so one programs Set moves
both at one height. The program also keeps each program's grants row
(`Grants { grants, targets }`), which only the validators' vote sets
(`Op::Grants`) and a network's founding seeds from halo's `Genesis.grants`:
the capabilities its slots may hold, and the programs other than its own that
its slots may submit to. `Slots { node }` answers a node's slots, each with its
program's grants row.

**What a computer's owner gave each program.** The vote says what a program may ask for, and the owner of
a computer what it gets there, each program by itself: the halo program keeps a row for each program and
computer (`abi::role::halo::GIVEN`, then the computer's key and the program's name, an `Open<GivenTo>` with the slot
it was given for), and only the computer's owner writes it. The row names the powers, the programs it may
submit to, the folders its commands may be shown and which of them they may write, and the servers on this computer
it may ask (`Given`). The halo reads it proven, beside the slot, and holds each ask to it and to nothing nearby
(`crates/halo-node/src/placed/given.rs`): what is in no row is not given, even where another program there has it.
The halo program says by `GIVEN_BY_NAME`, which holds the code that keeps these rows, that they are to be read. Under any
other code, one from before the rows or one gone back to, a program has what that code says of the
computer as a whole (`OWNER_GRANTS`), every server and, for its commands, every folder to read. A halo says that it reads the
rows as it tells the program what it is (`Runs::reads_given`), since a program can give one power
to one program alone only where the halo tells them apart.
Three powers were a part of another before they had a name: `confined` of `shell`, `abroad` of `lane` and `upload` of `submit` and
`process`. `accepts` in `halo-node.toml` that names the whole names its parts too, and a halo gives them with the whole
under a halo program that keeps no rows.
Coordinators: the network's list of coordinators, each a key and the address it answers UDP
at, with a sequence, which only the validators' vote sets (`Op::Coordinators`) and a founding
seeds from what follows `Genesis` in halo's params, the founder's `coordinators.toml` or else its pack's, so the
sequence an app already holds goes on. A coordinator (`halo coordinate`)
tells each key linked to it the outside address it sees it at and passes an introduction to the
key asked for. It is also the introducer a network is found at by its link ("A network opened by its link"
below), and what it carries for one is its only traffic. A node links to every listed coordinator and dials a key one introduces only where
its admission takes it: a key an account holds, a halo key an account key signed for over this
node (`node_seal::reach::Proof::Account`, since a device's account key may be ML-DSA or SLH-DSA and a halo
key is Ed25519), or a device a standing identity invite vouches for (before founding, a key
proven with the setup code). That gate (`halo::Admission`) decides whom this node's address is
revealed to, by whichever road a key comes: one that links in at the node's web address, knowing no
other, is put to it too, with the proof it says over that link (`Proven`), and until it is let in it
is told no address, is dialed nowhere and is asked for at no coordinator, while its link carries its
lanes as ever. A computer an account comes to hold later says so over the links it has (an empty
`Proven`), and is asked about again. A build from before `Proven` says none there, and stays on that
link until a coordinator introduces it. A key it turns down is told that much and no address. A halo node asks the same of
identity, in the same order, through the node it goes through (`seating::introduced`), and one that
reads no answer lets nobody in. A key that already knows the address
links in as any unseated key links to a network's node
(`halo::Admission::strangers`: once founded the node takes such links, as halo nodes and joining
residents need; before founding it takes none), and over the lane it gets what the node's own door
serves anyone at that address, whose authority is signatures and read lists, not the link. Its
`GET /v1/access` answers its access info (`node_seal::reach`): its key, the
name of its network (`setup` before its founding) and the coordinators with their
sequence, signed by the node, as one `ducktape-access:` text; `?after=<sequence>` waits until the list is newer. That text is fixed.
It is the way in for an app from before networks opened by their own link, and for a node not founded yet.
What a person copies, sends or scans of it is one link (`Pass::linked`): `duck://#` and the text's letters in
capitals, which a QR code writes short. It names no page, so nobody serves anything for it to open; a device
opens it once it has the app. The letters say by their shape which text they are, so the link carries no prefix.
`Pass::read` takes it, and refuses the text a network makes to add a computer by, which no node signed.
`Pass::handed` takes that one too: a joining halo reads the text it is started with by it, whichever way it
is started (`halo join '<invite>'`, `--join`, inside another program), so whoever passes on what a node's address
answered reads it by `Pass::read` first, as the app does. It also takes the forms given out before it: 🦆 in place of the prefix, and the prefixed text after the
`#` of any page's address. An app also reads
`ducktape-home:` text, which may gain fields and ways to a coordinator: a node with more to
say answers it beside this one, to an app whose request says it reads it. Its signing and
proofs sit behind node-seal's feature `reach` (Ed25519 links aws-lc, which a phone's NDK may not
build), so a client that only seals the setup channel leaves it off. An app that reaches
no address of the node asks its coordinators for an introduction and speaks the node's API over
the `ducktape/halo` lane, which serves the same routes as the node's own HTTP, less the relay
and seen routes that need a socket address and the HTTP doors of its halo's lanes, which are for a
plain HTTP client.

**A network opened by its link.** `duck://tls-65e87242` opens a network for a device that knows nothing else of it. The
crate `finding` says what proves a network and `crates/ducklink/README.md` how the link reads; this is how the
two ends meet. Each node that runs the network signs a card of it (`GET /v1/card`: how the network began, which
computers run it now, whether anyone may join, its coordinators, and no address; with `?since=<a set's digest in hex>`
it adds how those computers changed since that set, as an introducer answers) and hands it to each coordinator the
network chose to be found by, over a stream of its link there that it keeps open; it hands in another when those
computers or who may join change (`noded`'s `card/registering.rs`).

A coordinator somebody else runs remembers a network only where the network chose so: listing one is no such choice.
The halo program keeps the choice beside its list, as the keys of the coordinators chosen
(`abi::role::halo::OPENS_BY_LINK`), and a network without that row is found by its link nowhere. Its node keeps in
`coordinators-told` in its workspace whom it told, before it tells. When the network takes the choice back, or takes
that coordinator off its list, each of its nodes has the coordinator forget the network (`finding::Ask::Forget`) and
keeps a link to it until it says that it did, so a node that was off that day does it on its next start.
Whom the network lists and whom the node told are both said to one place (`noded`'s `card/whom.rs`), which alone
decides whom the halo keeps a link to as coordinators. A node tells a coordinator either thing only once it applied a block a quorum signed after the stream to it began: one that wakes
with an old state would otherwise register a network that withdrew meanwhile.

For as long as a chosen coordinator takes its
card, the node declares `found-by-link` in its member record (`carrier::valset::FOUND_BY_LINK`), beside the frames it
reads (above), so a program that writes a link knows whether it leads anywhere; it takes the word back once each has
said that it took none. A card stands while that stream does. The
coordinator, here an introducer, keeps of each network its name, the digest of its first block, and the keys of the
computers that run it with each signed change of them, in `remembered/` in its workspace, so
a network that is away is told from one nobody ever registered (`halo-node`'s `introducing.rs`). An entry goes when a
computer that runs the network has it forgotten, and once none of them was connected for 90 days
(`abi::role::halo::REMEMBERED_DAYS`). What a core kept unasked, from before a network could choose, stands in
`introduced/` and is deleted as the introducer starts. The introducer keeps as many networks as
`halo coordinate --keeps` says, none unless the operator says a number; the crate `finding` says which gives way.
One whose first block names no computers is entered once by its operator with `halo introduce <CARD>`, the text
`ducktape card` prints on a computer that runs the network, after that network chose the coordinator; one it had
forgotten is entered again.
Whoever comes and registers nothing is named nowhere on its disk, nor by what it logs unless `--log` asks for more:
`older-ways/` holds an empty file for each way that only an older build goes (`halo`'s `Old`), and the date of the
file says when somebody last did.

Whoever has the link asks an introducer for the network (`Halo::look_up`) and takes the card only as `finding` says
it may, then asks to be carried to the computer the card names (`Halo::introduced_by`). The introducer joins a stream
of the asker's link with one of the computer's, and the two make a halo link of their own over it, so it reads nothing
of what it carries and either end tells no address. It carries so many at once
(`halo coordinate --carries`, none unless the operator says a number), each up to
`introducer::BYTES_A_LINK`; past the first number the one it carried longest gives way, and a link that took its
bytes ends. Once all of them together took the bytes of a day (`--carries-a-day`, from midnight to midnight UTC), no
other begins that day: those under way go on to their own end, so a day costs at most that and one link's bytes
for each it carries at once, however often the introducer starts again, since what they took stands in
`carried-of-a-day` in its workspace before they take it. Introductions between devices go on as ever. Each stream
at an introducer has room of its own for what is sent and not read yet (`quic.rs`'s `Room::at_an_introducer`), so somebody who stops reading holds up no other. A carried link opens the lane
`ducktape/halo` alone, and everything that answers it knows that it was introduced
(`connections::Held::introduced`): the computer answers what a device needs to be let in and no more
("Anyone else is told only how to come in", below). A device tells the computer it was carried to where it is only
once it keeps that computer (`Halo::peer`), since a computer that knows no key of its would turn it down. So once an
account holds its key, the device says again who it is (`Halo::names_itself`, which also asks anew whoever turned it
down) and keeps the computer; the two tell each other where they are as any two do and link directly
(`Halo::sought_directly`), and the introduced link gives way.

A coordinator is no relay, and nothing here falls back on one (orthory, lab 1051, and the comments on the short
link's page). It introduces two computers to each other, and where no direct path opens between them they go by
another computer of their own network or not at all. The first link of a device its network does not know yet is the
one thing it carries, so that whoever merely holds a network's link learns no address of somebody's home. An
introducer cannot tell what it carries, so the computer at the far end keeps to this: over a carried link it answers any key
what a stranger needs to be let in, tells a key it knows only whose it is besides, by which a device learns that it is in,
and takes no frame but one to the programs that fill the identity and halo roles, and the one by which a computer
asks to be enrolled as a node (`readers::judged`, `readers::lets_a_key_in`). So no client has an introducer for its
way to a network it is in already.

**A page of a network at home, in a browser.** A program can hand somebody with neither the app nor an account a link
with a key in it, which opens one thing (the identity program's `opens`). The page behind such a link asks a network
at its web address, and one that runs behind a router at home has none. There the browser links to the home itself by
plain WebRTC, over the sockets halo holds already (`halo`'s `browsers.rs`), and each data channel is one HTTP/1.1
connection to the routes of the lane `ducktape/halo` (`noded`'s `browsers.rs`):

1. The page signs an offer, which names the network by its id, with the key in the link, and posts it to any node that
   has a web address (`POST /v1/meet`, `finding::Offered`), of whatever network.
2. That node looks the network up at the introducers it knows (`Halo::look_up`) and has the one that names it bring the
   offer to the computer its card names (`Halo::brings`). The computer asks its identity program, as anyone may ask it,
   whether that key opens something now, and answers a key that does alone. Where one of the network's members registered
   a `wss://` address (`seating::has_a_web_address`) it answers none (`finding::Turned::Addressed`): a page reads that
   network there, and whoever put the address before the computer may have done it so that nobody learns where it is.
   The computer declares that it does so in its member record (`carrier::valset::BROWSERS_BY_ADDRESS`, `noded`'s
   `speaks.rs`) as it starts and as each epoch opens, and answers none for as long as the record says it. So a program
   that tells people what a link gives away reads it there, and where the word is missing, as from an older core, the
   computer may lead a browser to where it is.
3. The node checks that computer's signature over the offer and the answer, and tells the page the answer and the
   addresses of the introducer.
4. The browser calls each address in the answer and then the introducer, as WebRTC does (STUN). The introducer tells the
   computer where such a call came from (`finding::Ask::Seen`), and the computer calls the browser there. Once the two
   hear each other the computer has the introducer tell it no more.

So of each such link an introducer sees one offer and one answer, each at most 4 KiB (`finding::MOST_OFFERED`), and the
browser's calls, about a hundred bytes each. It neither answers those nor passes them on, and drops them unread once the
two are linked. It never carries what the two say, and where no direct path opens the page opens nothing. A computer
whose core is older gives no answer, and the page is told that it is so (`finding::Turned::Unheard`).

The computer calls the browser only once that one called here or at the introducer, since some carriers lose whatever a
phone sends to an address that sent to it first. An address an offer names counts for nothing, since anyone may name
anyone's: the computer calls only where a call signed with the passwords of the offer and the answer came from, and the
public addresses the introducer saw a call from, eight in all for one browser, and leaves a call from any other
unanswered. It hears an address only once that answered a call sent to it. Whoever comes so holds a link and nothing
else, so it is answered as over a link an introducer carried (`connections::Held::introduced`), though the two are
linked directly. A link holds a hundred data channels at once, and one more is closed without an answer, so a page with
more to ask has its requests take turns. It keeps a channel for its next request (`connection: keep-alive`) rather than
open one for each: a browser gives a new channel the number of one that has closed, and the computer closes a channel
without an answer whose number it has not finished closing (str0m's `sctp`), which the browser can't know.

No network needs a coordinator, and nothing here assumes one. A network that lists none is found nowhere by its bare
link, which opens on a device that knows the network already. Its invitation names the computer it was made on and where that is
on its own networks, such as a home's Wi-Fi or Tailscale (`ducklink::Computer`), never where it is on the internet, since a link
is passed on and only members and invited people may learn that. Whoever opens it from one of those networks dials the computer
there (`Halo::peer_at`), reads the card from it with `?since=` the set the link names, and takes that card by the rule it takes
an introducer's by, and only where that very computer signed it (`Sought::opened_by`), since a computer may answer with a card
it was handed (`halo-node`'s `by_link.rs`). From then on the device finds the computer by what that computer told it
at the last connection (`GET /v1/whereabouts`: each address on its own networks, and each it is seen at from outside),
so it finds it again until all of those have changed, and by a new invitation after that.

When a Set changes a slot's code, the halo loads the new code before it lets
the old go, and retires the old placement rather than stopping it: the old code
is handed nothing more, its lanes go to the new code, each run it holds
finishes on the code it started on, and work any of them leaves open is the
new code's. Each
follow the new code asks, by program and prefixes, opens `Seeding::Cut` at the
block the old code was last handed it, so what the old code was handed is
neither handed again nor read as lost; a follow the old code never had opens
`Seeding::Load` at the new code's load. Where no code ran in the slot before, a
load's seed names in `since` the last block an earlier load may have left work
of: the first this halo heard of, since another halo may have run here until
then, or the last before this one ended the slot's runs. What was written after
it, while the slot was placed and its code loaded, is new to it. Code that does
not load yet leaves the old code running until it does; code that cannot run on
the halo ends the old placement.

Work a slot was handed stays open until a run over it ended well, whichever
code ran it (`crates/halo-node/src/placed/tenancy.rs`). A run handed the load,
a head, a follow's seed or writes, or work left open before, that ends refused
or trapped leaves that work open, and the halo hands it again at each head
until a run over it ends well: blocks as `Unfinished`, a follow's writes as
`Unanswered`, one run each, joined where more than one run left some, with the
last run's reason. A follow is its program and prefixes, for its open writes as
for its windows, whatever number a code gives it: its writes are handed under
the number the slot's code asks it by now, and wait while that code does not ask
it. Code that asks other rows instead is seeded with every one of them
(`Seeding::Load`), so what they still ask for is handed there. The frames a run
sent with `submit` count too: when its node refuses one, or no block is known to
hold it, the work that run was handed is open again though the run ended well,
and a run that was handed none (a lane's) leaves the block it ran at. Runs that
submit one op at one head share its frame, and each is told what became of it. A frame a block holds counts as sent even when its
program refused it; a run that must know awaits `land`. So a placed program
keeps no list of what to try again: it returns an error for work a later run may
finish, and for work that can never be done it says so on chain and ends well.
Code that ends such work refused every time, as code from before this rule may,
costs one run a head for its blocks and one for each follow; the log tells the
first two refusals of the same work and then each time their number doubled.
A follow the node refuses is told once, as `Cut`, and asked again at each head.
Open work is kept in memory: a halo that starts again loads each placement, whose
`Placed` and seeds cover every block.

What a slot may ask is what the chain and its owner allow it now, not what they
allowed as a run started: a grant taken back is refused at a run's next ask,
even while the slot's new code does not load. What it began under one ends with it: the stream of a server its owner names no
more at its next chunk, the computers outside the network it kept or opened a stream to at once, and commands and runs as below.
Every ask there is stands on one list, `abi::asks`: whose things it answers, the powers it takes and what of the owner's row it
has to lie within. A halo answers none that isn't on it, and a test fails on an ask that has no line there. A run answers only
what that line admits, since nothing else makes what it puts in line to answer (`crates/halo-node/src/placed/run/admitted.rs`). A slot that leaves this computer
ends its runs, one that is only computing included.

A placed program computes as long as it likes, and nothing it does may keep the
halo's links from being served. Each poll of a run, and of the confined run a
`process` ask drives, first hands its worker to another thread
(`crates/halo-node/src/placed/aside.rs`), so the links, the heads and every other
run go on while it computes, however few cores the computer has to spare; a
slot's code is compiled on a blocking thread. The thread a run is polled on may
end before the run does, so a command that dies with its parent
(`dies_with_parent`) is started and waited for on a thread of its own.

A halo runs placements only as a light node: on each head it reads its slots,
proves each slot row, its grants row and its program's roster entry, and runs
exactly that code, read from the chain's blobs (a slot whose program has no
roster entry, no grants row or no `halo_call` export is left out on its own),
compiled once: what compiling made is kept under `<halo home>/images/` as a node
keeps its programs' (`crates/halo-node/src/placed/images.rs`), a later start maps
it, and what no slot here runs any longer is removed,
one run per event, each served only what its placement
grants: `http` (a request through this halo, `http.open` and `http.next` for a
body a chunk at a time, an open refused as `not_found` having sent nothing, and `http.pace`, answered as an
`Open<halo::http::Pace>`, for how long after its request an open stream's head and its newest chunk came; every
request form shares the placement's connection
pool, with HTTP/2 negotiated over TLS, but a response stream belongs to the
run that opened it; `http.while` is `http.open` for as long as a row stands: it names a row of any program's state,
which the run has read, and once a block deletes that row the halo lets the request go and closes its stream,
whether or not the run waits on it then, refusing the ask, or the stream's next `http.next`, as `stale`. So work the
network ended ends on the computer too, and the other requests of the run go on. The halo follows the rows for this
itself (`crates/halo-node/src/placed/gone.rs`), and while its node can't tell it of them the request goes on; a request may wait on a silent server for as long as that server
answers the pings its HTTP/2 connection is sent after 30 s without a frame, and one
whose connection leaves a ping unanswered for 15 s is refused; it goes to the public internet alone, past this
computer and its network, so before anything is sent it refuses a target, or a name, that leads only to a private
address, to one where a cloud serves its own machines alone (Azure's `168.63.129.16`, IBM Cloud's `161.26.0.0/16`
and `166.8.0.0/14`), to one this computer holds, to one in the `/64` of its own IPv6 address or to one the
coordinators the network lists see it at, its router's where one stands before it, and an IPv6 address that carries
such an IPv4 one, as NAT64, 6to4 and Teredo write them. The router's is known only while a coordinator holds a direct link to this
halo, and nothing tells apart another computer beside this one at a public IPv4 address of its own),
`loopback` (the same requests, sent to a server that listens on this computer and is named by its loopback IP
address, `http://127.0.0.1:8080/` say: no name leads there, and it opens neither the rest of this computer's network
nor, without `http`, the internet. Of the servers there only those the owner's row names answer, each an address and its
port, `127.0.0.1:8080` say, or every one where the row says so; any other is refused before anything is sent. A computer can do it unless its operator's settings leave it out, and takes it from
its owner alone, `is_its_owners_alone`: where the owner's row names it, never by default),
`command` (one command the computer's owner approved for this program, started, written to, read and answered while it runs,
as an approved command below; the owner's alone as `loopback` is, and lacked where no `Full` env runs, or on Linux
where none that leads past the computer alone comes up, tried as the halo starts from a copy of its own program in
`<home>/command-check`),
`counts` (what every program placed here did, by `halo.counted` below. The halo counts for itself and does nothing
on the computer for it, so a computer whose operator's settings name any grant can do it, named there or not),
`secrets` (files of the placement's own, values
sealed to this node for the program or a name a rename moved it from, each an age file to the
node's key of borsh (the program's id, the value), where a program that takes a value for one
thing of its own alone has the value be borsh (what it is for, the value), `Seal`: a value sealed as an age file
to a recipient the program names, with the halo's own randomness, `Make`:
a secret of the halo's randomness made once under a name and answered from then
on, `Random`: fresh bytes of it kept nowhere, `Sign`: the halo's key over
the program's own view statement, the bytes a view's `key.sign` makes for it,
and `Key`: an Ed25519 key made once under a name, kept where no secret ask
reads it and answered with its public half),
`process` (a run confined by the sandbox: landlock or seatbelt), `workdir`
(files inside the placement's folder, its `secrets/` left out: `Read`, `Write`, `Walk`, `Delete`, and
`Keep`, a write synced to the disk with its folders before it is answered. A link leading out of the
folder is refused, whoever made it. The computer's operator sets a name elsewhere, on another disk say,
with a folder or a link of that name in `<halo home>/outside/<the placement's folder name, or else its
program>`, where nothing a placement runs writes: a path that begins with the name is taken there and
stays there, and is refused `wrong_state` while it leads to no folder. For a placement that runs commands
(`process` or `command`) what the halo keeps of them in its folder is left out as `secrets/` is
(`process::is_the_halos`), or it could write its own command's record, or the image that confines them. One granted `confined`
names the env whose files it means and is refused every other path, since its commands could put a link where the halo is about to
write. One granted `shell` reaches anywhere), `submit` (a
frame signed with the halo's key at its newest head, addressed to the
placement's own program, a name a rename moved it from, or a target its grants
row names, any other refused
`unauthorized`, and `blobs`: bytes put as
blobs the network holds, answered by their ids, for a frame that names them, and
`land`: such a frame answered once a block applied it, with its output, or with
its refusal, and `blobs.put`: the same put answered with the bundle that holds
them as well, for its putter to `Release`. Bytes are put only where it is granted `upload` too, and so is
every run of steps, whose log is kept as blobs),
`lane` (streams and
datagrams on a halo lane its program registered, `Open` with an address and `Keep` only where it is granted `abroad` too,
since they tell a computer outside the network where this one is; a run's streams go when it
ends, a run handed a peer's stream ends once that peer lets the stream go or
the link under it is lost; as many of a placement's lane runs compute at once as the computer
has CPUs, a run that waits giving its turn to another, and a placement holds at most 1024 arrivals
unfinished: past them the next takes the place of the request at its door whose client it has waited for
longest, for the rest of a body or to take the answer, and where it waits for none there, a request at its
door is answered 503 and a peer's stream `backlog_full`; each
started one is a run of its own, holding a session to the node and as much memory as its program
takes, which nothing here bounds, and a halo, as a node, raises the files it may have open to the most
its system gives it), `confined` (commands in an `Env`, each kept to a persistent folder: its scope's own under the
placement's, of one plain name that is none of the halo's) and `shell` (workdir paths anywhere, commands in an `Env` of
the placement's own folder that nothing confines, and all that `confined` lets).
An env says how far its commands are confined. `Isolation::Unconfined` runs them as the
halo's own user; `Folder` has the sandbox keep them to writing the scope's folder
and each path it opens writable, reading the computer's system folders (on macOS the developer
tools their commands start too, below) and the
paths it opens read-only, on the computer's own network (Seatbelt included).
What it opens the owner's row holds to the folders it names, unless the program has `shell`
(`crates/halo-node/src/placed/opening.rs`). A path a program asks for is judged by where it leads, and that is what the
sandbox is told, but for the system's own folders, which keep their names. The path in the row is judged as it stands: it
counts only where no part of it is a link, or a command could move what its owner gave. And what lies in a folder that commands
may write, which is each one a row of this computer opens for writing, whichever program's, and each its operator opens to runs, is
opened with the whole of it or not at all, since such a command could put a link in the place of what was judged.
Whatever folder the owner gives, what a node or a halo keeps on this computer stays out of it: its key, its programs' folders
(the program's own too, since its secrets lie there, but for what the program itself put in it),
each workspace of the ducktape home and what the service manager runs (`node_home::kept_here`), the folder around it opened child by child.
Commands under either are told their node in `DUCKTAPE_NODE`: the halo's own door
on this computer, and that door at an address of the command's own (below) unless the node says, as the command
starts, that the network answers others than its own accounts and computers too. They are
told the network they work on in `DUCKTAPE_NETWORK`, its link id as a compute run is told it,
where the node answered as the command started.
`Full` confines them as a compute run does, in that same folder: on Linux in
bubblewrap with namespaces, `/proc` and a cgroup of their own, a
network of their own through pasta reaching their node (`DUCKTAPE_NODE`) and the
TCP ports it names alone, and Landlock and seccomp inside; on macOS under
Seatbelt with that network rule. A computer that cannot confine fully (a kernel
below Linux 6.12, no `bwrap`, no `/proc` of a run's own or no cgroup for runs) refuses a `Full` env
with its reason and never confines it less. Every confinement is built in
`crates/halo-node/src/placed/env.rs`, which hands each system folder to the
confiner under the name it was given: bubblewrap binds a path at
that name, so a symlinked one (`/lib64` to `usr/lib`) stays where programs look
for it. The asks that name a `Scope` or none
(`Run`, `Start`, `RunWithin`, `StartKept` and their kin) are still read, each as
the env it meant: a scope's as `Folder`, none as the placement's own,
unconfined. The workspace program of a network founded before 19 December 2026
sends them to whatever halo it stands on. A confined env's workdir asks are answered by a child of the halo's
own program under its folder's rules, and a command it starts is read and stopped
only within that env). Every placement may read its own `Placement` and the `process` asks its
halo takes (`process.takes`, their tags in ascending order), ask for a proof at
its run's close (`prove`), wait until its node proves a close at a height it names
(`prove.from`, below), read blobs by id in one ask (`blobs.read`, each answered as
its kind and bytes, from what the halo keeps of its reads, below, or from its node,
or none where its node holds none), read its
node's release offers (`catalog`, a borsh `halo::CatalogAsk` with a positive limit,
paged at `halo::MAX_PAGE`, answered by the linked member over the halo lane
from `/v1/catalog` under the same blob read policy as its own API, as `halo::CatalogPage`:
only ids, titles, summaries, dependencies and the next cursor, not a chain proof
or an install operation), read what its node says of the chain (`health`, a borsh
`halo::HealthAsk`, answered as the node's own HTTP answer to `/v1/health`, which a
network that answers its own accounts and computers alone gives nobody else; `health.counted`, a
borsh `halo::HealthCounted`, asks the same with the lists of `/v1/health?counted=`), read what its halo
did since it started (`halo.counted`, answered as an `Open<halo::HaloCounted>`. What a program did is its own:
one is told its own runs, asks and landed ops alone, and one granted `counts` those of every program placed here,
with what the lanes carried, which no program is told by itself. A halo program from before that grant names it for
none, so while it has no row at `COUNTS_BY_NAME` every program is told as if it had it, and what reads the counts of
such a network goes on reading them. It tells: the runs of each
program placed on it that ended and those that ended refused, a stream that went first being no refusal;
the ops they waited to see in a block (`land`) and how long; the keys it is linked with, those it reaches through
a relay alone and the links that ended, of them those neither side let go; what it may still write to the disk
its files are on; when it began to count, in ms by its own clock (`began_ms`), so sums told beside another moment
than the last ones started over from nothing; for each program and each name it asked the halo by (`asks`, counted
at the one place every host call passes, so for a program nobody has seen yet too), how many were answered, how many
of those refused, how long they took, together and one by one (`spread`, the buckets of `/v1/health` below, as
`landing_spread` has them for the ops seen in a block), how many wait now and how long the oldest of those has, an answer of a server
that fell silent being an `http.next` that waits, with two waits that no program asks for by name: `http.connect`, a
connection its requests needed, and `submit.landed`, a block that holds what it submitted; what the lanes on its
links carried; a round trip to the member it goes through; how many times it began to hear its node's heads; and,
like what the lanes carried with `counts` alone, what its process has in memory (`memory_used`), a node's in it too
where the two run as one, and what more that can take before it is held back or ended (`memory_left`): the least left
below any limit of its cgroups, less what others there hold, or on the computer where that is less. The files that
were read into memory are left, since the kernel takes those back first, and swap is not counted. A halo in an app
says neither, since the process is the app's. A
field an earlier halo does not have reads as none; one from
before either ask refuses it `unsupported`), log a line (`log`, a borsh `halo::LogLine`, in the program's log
below), and ask any program a query (`query`), asked as the
halo's key, the signer of the frames it signs, or the
same at a head no lower than a height it names (`query.at`, a borsh
`halo::QueryAt`: a pin below it is let go and the halo pins again at each head
its node tells until one reaches it, as a lane server answering a peer that read
at a newer head does), or the same asked as a key `Key` made (`query.as`, a
borsh `halo::QueryAs`, served with `secrets`: a query a program answers for
that key's account, a name no key is kept under refused `not_found`), put a query to
code it names, run on this computer with nothing of the network to read (`query.here`, a
borsh `halo::QueryHere`: nothing of the query reaches the halo's node, which is asked for
the code's bytes alone, once; a halo from before it refuses the ask `unsupported`), and `hold`
the placement, answered once no other run of it holds it and held until the run
ends, while the halo hands the placement no head (the next head's `since`
covers the heights between). Each of `query`, `query.at` and `query.as` is
answered whole by the halo's node (`/v1/query`) in one ask, within the fuel that
node gives a query (`--query-fuel`). A halo whose light node verifies believes no such answer: it
runs the query itself as the kernel runs it, over the roster's code and rows
proven at the head it pins, one ask of its node for each row.
The halo hands each head to the placements it runs
beside its own reads of its listing and its slots, so a read its node has not
answered keeps a head from no placement. The halo keeps the placement loop
(`Host::run`) on the heap for the life of the host. Otherwise the service loop
carries all the placement work inline, and in a debug build its temporary
copies can fill the worker's stack while it reads the slots.

Whether a placement is handed heads is
its code's to say: a custom section `ducktape.halo.heads` holding one borsh
`halo::Heads`, read once as the code loads. `None` is handed no head, so quiet
blocks start no run of it and pin nothing at its node, and `Each` is handed each
one. What a run left open is handed to either at each head until a run over it
ends well. Code
without the section, or whose section says what this halo does not know, is
handed each, as every placement was before code could say. Code whose work is
rows of the chain follows those rows (`follow`) and says `None`; `Each` is for
work no row's change announces, such as a clock or another network's peers. A run's proofs are all made at one close: its
first `prove` pins the newest close a block stamped (`/v1/pin/close`, below),
every one is proven at exactly that close (`/v1/prove/pinned`) and checked by
the halo's light node under the trust it held when the close was pinned (a trust
that moves on at an epoch boundary never refuses a read pinned before it), and the pin ends when the run ends, so the rows a run
pages back through prove at the close its first page did. A run woken by what a
block wrote asks first `prove.from`, a borsh `u64` height: it is answered, with the
height of the close, as soon as the node proves one at that height or past it, and
every `prove` asked from then on is made at that close. The run's earlier close, if
it is below that height, is let go once no proof is being made at it. The block's own
head reaches a halo a block before its close is provable, so a run that asked
`prove` alone would prove the block before and wait for the next head. Its own rows it reads directly: its query
is a borsh `abi::Scan` of a program's rows, which the halo pages at
`halo::MAX_PAGE`, asks its node's `/v1/scan/pinned` for at the step's pin, and answers as `halo::Rows`
holding only the rows in the range its light node proves, with where the next
page starts. Each step of a run, its start and every resume, reads at one head its
node pinned (`/v1/pin`, below), at or past the head that woke the run and the
previous step's pin; the halo pins again at each head its node tells until one is, and
hands the step an `Env` whose height and
time are that block's; every row the step reads is read at the pinned head, so
the step's env and its reads are one head. A halo's runs share that pin
(`crates/halo-node/src/placed/run/pins.rs`): the first step after the halo hears a head has the
node pin one, every later step of any run reads at the same one without asking, and
it ends once the halo hears the next head and no step reads at it. A `land` tells the
block its frame landed in, so the step it resumes reads at the shared pin where that is at
or past the block. A step resumed
by an answer that may be of a block the halo has not heard yet and does not say which (a
query, what a process came to, since the blobs it left or was asked to put are landed
before it is told, a
catalog page, a proof, the bytes a peer wrote on a lane) has the node pin a head after that
answer. Of a lane's asks only `Read` brings back what the peer wrote. Sending a piece,
finishing the stream or having the halo forward it reads on at the shared pin.
Steps that need a new pin while one is on its way share the one asked once it is there, so
a halo has two on their way at most at one head. The other runs' steps read on at the newest
pin answered, never waiting for one that only another run needs, and at the new one once it is
there, so a run that a lock or a `hold` let in reads what the run before it landed.
A halo whose light node verifies then pins the newest close a block stamped at
or past that head (`/v1/pin/close`, below, which waits for one at the head it is
asked with), pinning again at each head its node tells until one is: the step's env is that close, its rows are listed from the
close's state and each is proven at exactly that close (`/v1/prove/pinned`) under the trust taken
with the pin, so
its env, its list and its values are one proven close, never below a head the
run has seen or a write it landed.
A halo's runs ask its node on one session (`/v1/session`, below), which stands from
one run to the next and is opened anew once the halo's heads come on another stream:
their pins, the scans and proofs at them, their blob reads, their
catalog reads and the frames they submit all go on that
one socket, each under an id of its own, so no run waits for a connection to open
for any of them. The socket opens in a task of its own, so a run that computes keeps
it from no other. The proofs a run asks by `prove` go on a session of the run's own, since
the close they are made at stays pinned for as long as the run lives and a session
pins only so many. An ask of a
route `wire::SessionRoute` does not name goes as a request of its own, off the
session, so a read added to a run adds its route there. The lookup of where a
frame landed is such a request: its one answer names the blocks it was read
from, so it needs no other answer from the same connection. A session whose
socket ends fails the asks waiting on it as a node that is away does, and the
next ask opens a new one; a pin made on the lost one is gone with it, no later step
is given it, and a read
at it is refused `stale` as above. Whatever a run awaits goes on while the run
itself waits for its node (`crates/halo-node/src/placed/run/flying.rs`). A `land` submits its frame, then asks its
node where that frame's submission id landed (`/v1/tx/find`) at each head the
halo hears until a block holds it. An answer that finds nothing names the blocks
it read: once they hold the whole anchor window, the frame is in no block and is
signed again; once the window is over and the node no longer keeps all of it, or
is one from before the route, whether the frame applied is unknown, and the
`land` is refused `wrong_state` saying so. A node that restarts loses the frames
it had only pooled, so each time the halo's head stream comes back a `land`
still waiting posts the same frame again, as the carried frames of `submit` are;
one submission id lands at most once. A node that already holds the frame
refuses the second submit `duplicate`, which goes on to the same lookup.
A `query` or `query.at` the step awaits is answered at the head a step would read at then, at or
past the one it must reach, or, as its node answers it whole, at
the newest that node has then. A node that serves no pins refuses the pin, and the run ends
with that refusal. A read at a pin its node no longer holds (the node restarted,
withdrew its views or ran short of disk) is refused `stale`, and that is never the program's
answer: the step or the answer that met it ends the run as a refused run ends. So does
a blob the node does not have, where it may have let go of blobs released past the height the
run reads at: the halo asks it how far back it still has them all (`Holder::reaches`) before it tells a
program that a blob never was. A run that ended so is handed out again and reads at a newer head.
While a step of a run runs, while a call it awaits is answered through its node (a
`query`, a `blobs.read`, a `land`), and while a confined run it starts places its
inputs, the halo holds at its node the blobs released past the height that read
reads at. A step an answer resumes reads on at the height of the steps before it, so
an id one step read is still answered in the next. A run all of whose calls in
flight wait on something other than the node (an `http` server, the far end of a
`lane`, another run's `hold`, a process it runs or asks the next of, or the folder, screen
or input of the computer it runs on) holds nothing, however long that takes: the node could
otherwise delete no blob released since the oldest open call began. The step that
ends such a wait holds from the newest head the halo knows, so a program reads the
row again after the wait and not a blob id it kept from before. A halo keeps one hold
(`POST /v1/blobs/hold` through `node_client::Holder`, signed with the halo's
key), from the lowest height a read in flight reads at, else the newest
head, renews it from there once half the anchor window has passed and, once
refused, asks again in the next epoch; it logs `placed_reads_retained` when a hold opens after none was
held, `placed_reads_retained_from_later` when its node had let some of those blobs go,
and `placed_reads_unretained` when its node first takes none.

A halo asks its node for a blob once and keeps what came as a file under
`<halo home>/blobs-read/` (`crates/halo-node/src/placed/blobs.rs`). A `blobs.read`, the
blobs a query reads, the code of a slot, the core the halo moves to and the inputs of a
confined run are all read there first, and the node is asked only for the rest: a
conversation a model is asked with again costs the line what was added to it. A
kept blob answers nobody its node would not have, since a node judges the halo's own key
and every placement may read any blob by id. It is checked against its id at every read,
and one that is damaged or gone is asked for again. One that no read took for 1024 blocks
leaves, and so does one the network let go of, since no row names it for a program to read.
Those unread longest leave sooner where all that is kept would weigh more than the disk has
left after it. A halo empties the folder as it starts and keeps blobs from its first head on, and one
that runs in its node's own process keeps none, as its node's store is on the same disk.

Each extension is a program in programs and its placed code, which stands in the
program's folder as `halo` (`crates/app/<name>/halo`): the program keeps its
own queue of work and the placed code finds its work there.

Egress's placed code (programs `crates/app/egress`) serves the
services whose endpoint is its code (egress `Endpoint { service, endpoint }`
names a service's endpoint: a blob of kind program and the capabilities it
needs). It follows the requests elected to its node and sends each as it lands,
answering whole or as the reply's events; a load fails what an earlier run
on the node left half done.

Every node records a close at each block that closes an epoch, whatever programs
its network runs: the proofs built from it are how a reader follows the
validators from an epoch it trusts, a computer that slept through their change
included. It also remembers each block's close
until a later block stamps one of those heights, so on every network whoever opens it by its link can check the block
it signs over against the computers it goes by. A close is
the program roots, the commitments' log sizes and the validators of the epoch
after it. It keeps that close, and the block whose record names it, its
opening, with that block's certificate, in its block history (`history/` in the
workspace), so they survive a restart; `POST /v1/prove` answers proofs from
them. A proof needs that block to be final and nothing it does, so the node opens
the close as it takes the block up, before it executes it, however long that takes. The node holds its view of each close until a later height is stamped, and
keeps the newest stamped close's view for close pins; when the node stops it
lets these go with its other views. Carrying packets between linked networks is crosspond's placed code
(programs `crates/system/crosspond`), on a halo lane.

`/v1/catalog` takes a borsh `CatalogAsk { after, limit }` and answers a
`CatalogPage { offered, next }` of the app catalog of the release channel the
node was built from (`DUCKTAPE_PUBLISHED`, else
`https://dl.ducktape.industries/ducktape`), as setup's `Catalog` in the
catalog's order. A first page (`after` none) reads the channel's `release.signed.json`
and, unless the workspace's `apps` folder already holds it, downloads the
`programs-<sha256>.tar.zst` it names, refusing one whose bytes are not that
sha256; later pages read the same pack. So every node, founded, joined or
started from a genesis, offers the apps its channel publishes, and a halo
answers them from its source, as every `/v1` read. `/v1/pack` takes the same ask and answers a
`PackPage { packed, next }` of every blob that pack holds, each an `Open<Packed>` (`docs/growing-shapes.md`) with
its name, its kind, its id and its framed length: each program's and view's code and each halo guest's (`*.halo.wasm`), of kind `program`,
then what `catalog.toml` lists under `[[blobs]]` (`name`, `kind`, `file`), such as the web app, of kind
`web`. `/v1/catalog/put` takes a
signed blobs `Put` as `/v1/blob/put` does, without the bytes: the node stages
each named blob from the pack it last listed, or one of kind `core`
from what `/v1/core` took, refusing one it does not hold under the kind named and
a put that names one twice, and pools the frame. `/v1/consent` takes a frame addressed to `$consent`
carrying a borsh `ConsentAsk { account, generation, expires_at }`, signed by the
node's own key (any other key refused `unauthorized`), and
answers `Consented { key, proof }`: the consent (identity's `Admission` under its
consent namespace) of the node's key to joining `account`, which that account's
manager sends as identity `AddKey`: so the founder's account comes to hold the
first validator's vote.

### The node API on a halo's computer

`halo` answers on its HTTP the node API that programs on the same computer
call, such as git over `duck://`. Reads (status, queries, blocks,
blobs, `/v1/changes`, `/v1/watch`, `/v1/heads`) go to its source, and writes
(`POST /v1/submit`, `/v1/blob/put` and `/v1/blob/put/part`) go to its relay,
each answered with the status and body the member's own HTTP gives. Its
sockets, `/v1/session` among them, take a message of at most
`wire::SESSION_MESSAGE_BYTES`, as a node's own session does. The halo
reaches its relay through a tunnel it listens for on a Unix socket in its
workspace (`halo-member.sock`, mode 0600, so no host firewall stands between
them and no other local user rides it), however deep the workspace lies: where
the socket's path is longer than an address holds, the process binds and dials
it by its folder's number instead (`tunnel::address_of`). A connection waits there while the halo
has no member to go through (§ Halos). One that the member refuses or fails, or
that finds no linked member telling its heads, has the halo ask its members
again, once; if it is refused again the tunnel closes it, so the call asking
through it fails instead of waiting.
Each time the member it goes through changes, the calls made from then on go on
connections made since (`Client::over_ways`), and a node's own asks do each time a link
of its begins or ends. A connection kept from before may go over a link that has ended
and not have heard so: a call sent on it is cut, and whoever made it would wait for a
change that had already come.

## Configure a node

`ducktape run` reads `node.toml` from the workspace. The file is optional,
and every key in it is too. Every `ducktape run` flag has a key, named like
the flag with `_` for `-`. A flag overrides the file, and the file overrides
the built-in default. `listen` and `halo` have no default: a plain `run` on a workspace that
founded or joined refuses to start without them.

An address you name, by a flag or in the file, is the only one its socket may have, since
something of yours may point there, such as a proxy or a firewall's rule. Where another program
has that port the node does not start, and the service that keeps it starts it again every ten
seconds until it has it.

Where neither a flag nor the file names `listen`, `http` or `halo`, then setup, a join, `start`
and `service install` pick a free one, keep it in the file and list it in `picked`. Which ports
are free is the system's to say at each start, so where another program has a picked port the
node serves that run on a free one of the same host, logs `socket_missed` with both addresses
and leaves the file: its next start asks for the usual one again. Write another address over a
picked one, or take it out of `picked`, and it is one you named. A file from before nodes kept
`picked` lists none, so each address in it holds as one you named: take out the line of one you
never chose, and the next `start` or `service install` picks it anew.

A node waits for a picked port too where somebody was told of it. One is a port the network sends
other nodes to, because the node's member row names an address or a halo address: they would meet
the other program there, so the node ends naming both. The other is the `http` of a node its
service manager keeps, which `service install` printed.

The halo the node runs has a file of its own, `<workspace>/halo/node.toml`. It takes a free port
for one another program has, whoever named it, because nothing starts that halo again while the
node runs.

A key this
build does not have is left unread, and the log names it as the node starts
(`setting_unread`): the file a workspace is started as may be older than the core
it becomes, or newer than its `node.toml`. A misspelled key shows only there, so
read the log after you write the file. A value a key does not take is an error.
A flag an earlier build read and this one does not is taken and does nothing, because a
service may still start the node with it.

```toml
listen = "0.0.0.0:9000"       # --listen; no default
http = "127.0.0.1:8844"       # --http; default 127.0.0.1:0
tls = "127.0.0.1:9443"        # --tls; default none
halo = "0.0.0.0:9100"         # --halo; no default
live = "0.0.0.0:9200"         # --live; default none: desktop clients take the websocket on the http port
log = "info"                  # --log; default info, and with neither a terminal shows warnings alone (`ducktape logs` prints the rest)
block_cpus = "0-5"            # --block-cpus; default none: block and rpc threads share every CPU
own_halo = true               # default true: the node runs its own halo from <workspace>/halo
router_port = true            # default true: ask the home router for one UDP port to the node's door ("The door" below); false asks it nothing
follow_core = true            # default true: run the core the network's vote adopts; false stays on the core that runs here until `ducktape core accept`
halo_owner = 7                # --owner; the account that halo asks to own it at its first join

[load]
halo_egress = 10000000        # --halo-egress; default unlimited
halo_inbound_streams = 512    # --halo-inbound-streams
halo_datagrams = 2048         # --halo-datagrams
blob_serves_in_flight = 32    # --blob-serves-in-flight
blob_backlog = 128            # --blob-backlog
blob_gatherers = 8            # --blob-gatherers
live_session_inbound = 1024   # --live-session-inbound
live_session_outbound = 4096  # --live-session-outbound
live_group_queue = 256        # --live-group-queue
live_peer_queue = 1024        # --live-peer-queue
live_lane_per_sender = 256    # --live-lane-per-sender
live_linger_ms = 5000         # --live-linger-ms
asks_at_once = 6              # --asks-at-once; default the CPUs that answer requests: how many asks of one account run at once, and how many streams the git objects this node lacks come in, which are its blobs of a SHA-1 id
query_fuel = 1000000000       # --query-fuel; default the network's fuel for one frame
proven_closes = 4             # --proven-closes; default 4: how many closes back a deleted row still proves at the newest close
keep_blocks_days = 30         # --keep-blocks-days; default 7, and fewer where the disk is short of room: for how many days this node keeps the network's blocks, or "all" ("The blocks a node keeps")

[consensus]
leader_timeout_ms = 1000          # --leader-timeout-ms; default one block time
certification_timeout_ms = 30000  # --certification-timeout-ms; default 30 block times
timeout_retry_ms = 2000           # --timeout-retry-ms; default 2 block times

[artifact]
origin = "https://artifact.example.org"  # --artifact-origin; default none
pages = ["https://example.org"]          # --artifact-page; once for each page
```

The top level says where the node is reached, what it logs and which CPUs
its block threads run on. With `block_cpus` set (a Linux CPU list such as
`0-5` or `0-3,8`), `ducktape run` pins its first thread to those CPUs before
the block runtime starts. Its workers, including the ones that write blocks,
take those CPUs even when a thread on another core starts them. The thread
that applies blocks has no other work, so a vote or a link's answer need not
wait for that thread to finish a block.

The node opens its stores and prepares programs on the other cores, where
it also answers RPCs, tidies blobs and compacts tables. A disk flush can
need the very CPU that asked for it. So the database's commit threads and
its file syncs take the block CPUs. When a worker keeps a large blob, it
hashes and compresses the bytes on the other cores and uses the block CPUs
to write each frame and sync the file. It returns to its own CPUs after
the job. So does a thread that maps a module the node kept: it hashes the file
on the other cores first. Without `block_cpus` the node leaves those threads
where they start.

A core with two threads is two CPUs to Linux, and what runs on one of them slows
the other. `/sys/devices/system/cpu/cpu0/topology/thread_siblings_list` names
the CPUs of CPU 0's core, such as `0,28`. So the node keeps its other threads off
the second threads of `block_cpus` too. Only where `block_cpus` take a thread of
every core it may use do they run on the CPUs `block_cpus` leave, or on all of them
where it leaves none. The log names their CPUs as the node starts (`rpc_cores`).
Fence the same cores, second threads included, off from everything else on the host
(a cpuset, or the static CPU manager for a Guaranteed pod; for what a halo runs, its
`run_cpus`), or other work still slows the blocks. A CPU the process may not use
stops the node.

`[load]`
says how much work the node takes on at once and how fast it sends over
halo; "Reach a node" describes each of its keys, and `ducktape run --help`
shows each default. A count in `[load]` is above zero, and every count but
`blob_gatherers` is at most what a tokio semaphore holds. `[consensus]`
holds the consensus timeouts. A computer's compute settings are its compute
offer on chain ("Run compute work"), never `node.toml`.

The block time is the network's: the founding file's until the validators vote
another, which every node takes up at the next epoch's first block without a
restart, so the defaults follow it. A leader rests up to one block time before
it proposes, so a view gives it that block time first, and the leader timeout
and the certification timeout both count from the end of it. The proposal is to
arrive within the leader timeout, and the node gives up on certifying it after
the certification timeout. Once a view has timed out, the node resends its
timeout vote every retry interval. It gives up on a fetch of a view's
certificate after one block time. A fetch of a past block goes to another peer
after one second, whatever the block time, since the part that fetches those
runs from the node's start to its end, through every block time a vote sets.

A validator does not wait for a leader it takes for silent: it votes at once to
skip that view. It takes a leader for silent once it has heard nothing from it
for the skip timeout, the certification timeout plus two block times, while it
heard a quorum all along. A leader it has yet to hear is not silent: after its
node starts, after another validator joins, and after the node itself was cut
off from the quorum for that long, it listens for the whole skip timeout first,
and until then a leader that is down costs a view its leader timeout. A skip
vote against a leader the others hear splits the votes. Once so many voted to
skip that the rest are fewer than a quorum, those who voted for the block skip
too, and the view ends. A split that only the vote of a validator that is down
could settle lasts until the certification timeout. A node that starts again
publishes its votes for the view it stopped in once more, and a validator alone
in its epoch skips a view whose block it voted for and no longer holds, since no
other validator voted for that block. So a network with one validator goes on as
soon as its node is back, however it stopped. The node keeps whom it has heard from one
epoch to the next (`Listening`, in `vendor/commonware-consensus`), so a new
epoch does not start the listening over.

`ducktape run` refuses a leader timeout or a retry interval of zero and a
certification timeout at or below the leader timeout set beside it. Timeouts the
block time in force does not fit (a certification timeout at or below the leader
timeout where one of the two is left to its default, a retry interval at or
above the skip timeout) are left out with a `timeouts_unfit` log line, and the
node runs at the block time's defaults.

A peer link is dropped and dialed again after twenty seconds in which
no bytes move on it. A message that is still arriving keeps its link alive
however long it takes, so a large block on a slow link is never cut off. The
node pings each peer every five seconds, so a healthy idle link is never
silent that long. Neither follows the block time, which a vote may move while
nodes run, so every node uses the same values. The node's `node_started` log
event carries the timeouts as they run, the leader's and the certification one
each with that first block time, the link timeout and the ping interval.
A start reads no epoch the chain lived through: consensus reads an epoch's
validators from the state the first time it signs or verifies in that epoch
and keeps them, and membership seats each epoch as the node crosses into it.
A stop first waits until every live session has heard its `GoAway` and
closed, then has the halo the node runs for its network stop, where it serves
one, then ends everything that serves the node or brings it frames (the
RPC runtime with its HTTP and halo lanes, peer relays, reads, sessions and
halo dialing), cutting requests still in flight, so the writer's close waits
on nothing that is still asked of it. The pool takes its close before any
work queued ahead of it. The writer answers the stop once the state is
closed, so marshal's archives, the activity index and the history store
close right after it. A stop logs `node_stopping` with each step as it
finishes, in order: `sessions_gone`, `halo_stopped`, `serving_stopped`,
`changes_hung_up`, `pool_closed`, `consensus_stopped`, `state_closed`, `writer_closed`, `marshal_stopped`,
`links_closed` and `activity_closed`, whichever is first, and `history_closed`,
then `node_stopped`. A node and the halo it runs each have links of their own, and
both close theirs before the process ends (`halo_stopped`, `links_closed`), as a halo
that is a process of its own does on a stop, so whoever was linked with either, on this
network or a linked one, hears of it at once and none waits out QUIC's idle limit.
The stop waits only until each close is sent, never for a peer, and each link
runs on its halo's runtime, whichever runtime dialed it, so the request runtime's end leaves none
that can't be closed. The process ends there: what the node holds only in memory is the operating
system's to free, so a stop never waits on it. A node whose state is
corrupt also waits for its readers (`readers_closed`) and lets go of its state
before it throws both halves of it away for a rejoin.

Whoever ends the node says why, and that is how the node ends. When the
writer cannot apply a block, take in a log's packs, read a bundle or take the core its network voted
(`apply_failed`, `packs_untaken`, `bundle_unread`, `core_untaken`), it stops the node itself,
and once the state is closed the process ends with that error, never as a stop
that was asked for, however well the rest closed (`Ended`, `Error::Broke`).
Only the vote's own answers end it for its core instead (`core_adopted`), and
the error alone says which end it is, whether a block or the core's landing
met it (`Ended::of`). A writer that ended takes no more blocks, but consensus
votes on until the stop reaches it, and marshal stores each block it votes for
(`chain::Taken`), so the next start is handed them all. The workspace's record, which
`ducktape watch` and the app act on, says to start the node again if its state
closed past the height it began at, or if it removed a corrupt state to join
again: the node's keeper does. Otherwise, a state that did not close included, it says the node failed
and why. The service manager reads no record: it starts the node again after
every end that was not asked for. A disk too full to take the record keeps the
one before it, so such an end reads as `crashed`; the process still ends with
what broke the node, and logs `end_unrecorded`.

## Reach a node

A node's address names a transport and a host, and the host may be a name.
Peers check who they reached by the node's key, never by its IP, so the
connection may pass through a tunnel or a proxy. A connection carries
traffic both ways, so a node need not be reachable: one that joins or is
founded without an address dials the others and is never dialed. Two such
nodes meet over the halo link between them, which the network's coordinators
introduce, on the same `/v1/p2p` a `wss://` address serves. Only that pair does:
where either names an address the other dials it. Two that dial each other at once
keep the connection the lower key opened.

- `tcp://host:port`: the `--listen` socket.
- `tls://host:port`: the `--tls` socket. The node presents a certificate it
  makes at start. Peers check the node's key, not the certificate, so a TLS
  proxy in front of the `--listen` socket serves as well.
- `wss://host[:port]` or `ws://host[:port]`: a WebSocket on the `--http`
  socket, at `/v1/p2p`. A node behind an HTTPS tunnel (Cloudflare Tunnel,
  ngrok) or reverse proxy is reached at `wss://` the tunnel's name; it
  opens no port of its own.

A browser page of any origin may call the `--http` surface: every `/v1`
answer carries `Access-Control-Allow-Origin: *` and a preflight is answered,
with no credentials. A read is answered by the key that signs it, as the
network's query policy says, and a write is a signed frame that carries its own
authority, so an origin proves nothing a node would check.

Halo is the network members move blobs over. It runs QUIC on UDP, apart
from the mesh. A member's direct halo address is the `host:port` other members
dial. An app founding can start without one. A founder can register one in the founding file or with `init
--halo-address`, a joiner with `run --join <source> --halo-address` (without
it, the `--halo` socket when its host is one members can dial, else it enrolls with no
direct address, as `clear-halo` leaves a member; a network whose valset is from before
that refuses it, and the join says to give `--halo-address`), and any member
changes its own with
`ducktape halo <host:port>`. A registered address with an unspecified or
loopback host (`0.0.0.0`, `::`, `127.0.0.1`, `localhost`) is refused. A
member with no direct address, such as one whose host name resolves only to
a proxy that carries no UDP, says so with `ducktape clear-halo`, signed with
its node key: members then seat it with no halo address and reach it only
relayed or punched through, and it dials no halo of its own, until
`ducktape halo` registers an address again. `run
--halo` names the UDP socket the node binds, where `0.0.0.0:<port>` is
right. The node asks its system for a receive buffer there of what one link sends before it hears
back (10 MB), so what comes in while a busy computer runs something else waits for it; Linux gives
as much of that as `net.core.rmem_max` allows. Each node dials every member once it is seated and keeps that
connection open, and a connection carries streams both ways, so a member
whose halo address takes no inbound UDP still takes part by dialing out. A
changed address is dialed from the next block on. Both ends of a pair dial at
once; when both dials land, both ends use the one the lower key dialed. The end that takes a dial
speaks first, the end that dialed speaks as it keeps the link, before anything else goes over it, and
only then does the link count at the end that took it. An end whose own dial is still on its way lets it go once the other's counts, and
that one the other end keeps already, so the two never let go of both. A link says `direct` as it closes
when another takes its place, a direct one a relayed one's or either that of one whose far end is silent, and
says no reason at an older far end that lets go a dial this node had counted: another stands or is being
dialed, so what was being opened over it goes on over that one, or waits for it to land. Halo says a reason whenever it closes a link for any other cause, and
what was being opened over a link that ends so fails, unless another link to the member stands. A dial to a member that
never answers ends when QUIC's idle timeout passes. A dial that brings no link,
because nothing answers, a hop on the way answers for the member (a reset, or
the HTTPS relay's gateway answering an error while the member restarts) or the
member refuses it, is made again once QUIC's idle timeout has passed since it
began; a change of the member's seat or address, or a coordinator's introduction,
dials it at once, and a dial under way starts over where that changes the
addresses it goes by. This is the one thing halo does because time passed (the port a
router opened is renewed on the clock too, as its lease is one; "The door" below).
A member that comes back dials its members itself, but no halo that is not one of
them, and when a broken path between two running nodes heals, nothing says so to
either of them (with no coordinator between them they hear of each other from no
one, and a coordinator both still hold has nothing new to say), so only the next
dial finds out. A refusal is no different: a halo that is stopping refuses every
dial until its process is gone, and a member that does not know the node yet
refuses it until it does. No other link says that either is over, so none is
waited on, whoever else the node is linked to.
When it starts, and whenever its own registered address changes, a node dials
that address as a member would. If it does not reach itself, it logs a
`halo_unreachable` warning with the address and the reason (`unresolved`, or
`undialed` once QUIC's idle timeout passes): members then reach it relayed or
punched through rather than directly at that address, and a network that does
not route a host back to its own public address fails that dial while members
still reach the node directly. `GET /v1/halo/self` answers whoever may read the node's records `Unregistered`,
`Unaddressed` (it cleared its address), `Dialing { at }`, `Reached { at }`
or `Unreachable { at, reason }`.

### The door

Beside a `--halo` socket bound to every address (`0.0.0.0:<port>`) a node binds a second UDP
socket, its door, which a phone or another computer comes in by from outside the node's network:
by IPv6, or by one IPv4 port its router opens onto it. So a phone reaches the node where the
punch below does not get through, as behind a carrier that maps each remote apart. A node whose
`--halo` names one address has no door, since its operator chose where it is reached.

The door takes a key this node keeps a link to, one a coordinator introduced and the node's
admission let in, or one that holds a link to the node already, and no other. It turns any other
away inside the TLS handshake, so a stranger never holds a connection, opens a stream or reads a
route there; no handshake resumes an earlier one, so a key let go of is a stranger again. A stranger
learns the node's key, and costs the node one handshake, counted with everything else that has proved nothing ("Connections
hold no more than the computer has left"). The `--halo` socket takes any key, as halo nodes and
joining computers need, so nothing sends the internet there: the router is asked for the door's
port alone, and no one is told an IPv6 address of the `--halo` socket's.

The door's port follows from `--halo`'s, so it is the same at each start: one of those above 49151,
which no service is given and no other node here was told to listen at (50060 for 9100), or any
free one where that is taken. A firewall on the computer has to let UDP in there, as at `--halo`.

A node whose computer has no IPv4 address of its own outside asks its router for that one port as
it starts: by UPnP, else by PCP or NAT-PMP, whichever the router says it speaks. The router lends
it for two hours, and the node renews it once half of that is over, asks again when the computer
moves to another network, when a renewal is refused, or when others see it at an outside address the
router did not name, as once an outage is over, and gives it back as it stops; one killed leaves it
to end with its lease or be its own again at its next start, since it asks by a number made from its
key, the same each time and told to nobody else, and on the few routers that lend a port only for
good it stays until the node next starts and stops. A router that has none of these, refuses, or is
itself behind another one (whose outside address is no one's on the internet) changes nothing else.
With `router_port = false` the node asks nothing. Such a node, or one its router refused, is reached
as well through a port forwarded to the door by hand, where it has the same number outside as in, at
any IPv4 address others see the node at.

`GET /v1/halo/door` answers the door's port and what the router said: `Unasked`, `Asking`,
`Unneeded` (the computer's own address is one of the internet's), `Open { port }`, `Behind` (the
router is itself behind another one) or `Refused { why }`; or nothing, on a node with no door. It
names no address, since whoever reads the node's status reads it too. With `?settled` it answers once
the router has. `ducktape status` prints it in words, and the log says `router_port_open` (at which
address), `router_port_behind` or `router_port_refused`. It answers besides whether the node's
system keeps it from the devices on its computer's own network (`kept_from_beside`), as macOS does
until its person allows it. The node finds that out as it is asked, by a byte to all of them that a
device which is merely away doesn't refuse, since a person may change it at any time and macOS tells
no program. `ducktape status` says it on a line of its own, `beside`.

The halo a node runs before its founding has such a door, and asks the router for a port the same way
while it waits to be set up, since an app may have to find it from a phone's network. It gives the port
back as the founding makes the network, whose node asks for its own, or as it is stopped. Any other halo a computer runs, a
halo node's or one that joins, has a door for IPv6 and asks no router for a port.

A node offers and dials halo's QUIC under one ALPN, `ducktape-halo`, whatever its
network, since it also links to a linked network's peers. What a link is with is the
far end's node key, which a dialer pins; no name tells one network's nodes from
another's. A node takes a halo connection from any key whose certificate holds a
well-formed node key, the way its `/v1` surface takes any client: the key may
open streams and send datagrams on the lanes the node serves capped below
`Critical`, at no higher a class than that cap. A lane capped `Critical`
(`ducktape/blobs`, what validators fetch the blocks they execute over) takes
seated members alone; a joiner syncs by proof, not over it. Its authority comes
from what it signs, never from the link. The node keeps a link to seated members,
to a linked network's peers and to its coordinators, dialing each again when its link drops. It opens streams and sends datagrams to
seated members, and on a lane capped below `Critical` also to a linked
network's peer or to an unseated key while that key holds a link to it, at
the lane id the key told it, so a node behind NAT is reached over the link
it dialed. A stream or a datagram begins with its lane's number, one byte the
chain hands out once; a lane opened after the last number, 254, has 255, which
every such lane shares, and its name follows that byte. Each end of a link tells
the other one enabled lane for each number, so one of the lanes that share 255
stands for them all. A node told one calls a lane it was not told by its name, and
the far end refuses the stream (`no_lane`) if it serves no such lane; a node told
none takes a lane it was not told as not served. It tells
its own address to a key it keeps and to one its admission let in, and to no
other, and dials no other either, since a dial shows where it comes from. It
takes the address such a key tells it, dials one it does not keep only while
that key holds a link and only at the IP the key's WebSocket came from, or
where a coordinator introduced it, and forgets
an unseated key once its last connection has ended and no ask of it is open. An
ask of such a key is over when a direct link from an address it named comes up,
or when the dial to those addresses ends with nothing, and one said again once
its link is up opens none. It passes an introduction on only from a key that
holds a link to it and only to a key it keeps or that holds a link, and drops it
when the asker's last link ends. It keeps, with each key, the peers it said something
of that key to, and a link that comes or goes reaches those alone: every key
without a direct link is introduced again only when the node's own address
moves, a key it keeps links, or its last link ends; an introduction naming no
address takes back the one before it.

The halo program lists the network's coordinators (`Coordinators`: each one's
key and UDP host:port, and a sequence that only grows), which the validators'
vote changes. A node keeps a link to each over UDP, offering the ALPN
`ducktape-coordinator` alone, so the coordinator's `Seen` tells it the public
address and port its NAT gives it. It asks each coordinator for an introduction
to every key it keeps, or that linked in and was let in, and holds no direct link to,
relayed or not, and asks again on each new link to a coordinator. An ask stands at the
coordinator while a link it came over does, and is passed on each time the key it is for links there,
so whichever end reaches the coordinator later finds the other there, also where one end alone
knows the other: a device left open is introduced again to a node that started again and knows
no device. A
coordinator (`halo coordinate`: the same binary under its workspace's key,
joining no network) takes any key's link, passes an ask on with the address it
saw the link the ask came over at in place of the written one, keeping beside it only the
written private addresses, one other port at that same address, one IPv6 address of the
internet's and the asker's web address, and carries nothing but the first link of a device that opens a
network by its link (above). One key may hold several links, one for each
network its device reaches, so an ask never takes another link's address. It lets go of a link
whose far end moves to another address, and the key links again and learns where it is seen now. A node writes to a
coordinator, beside the addresses it is reached at, the inside address its link
to that coordinator leaves from, as its host's routing picks it toward the
coordinator (QUIC names a link's local address only to the side that was
dialed, and a node is the side that dials), and the `ws://` or `wss://` address it is registered
at on its chain, if it has one. So a computer that comes to a network by an invite, knowing no address of it,
reaches a node behind a proxy or a NAT no packet opens over that node's web address, as its members do. An older
build passes over a web address it is told, and an older coordinator passes none on. A node dials the addresses a coordinator
introduces for a key it keeps or let in, so
two nodes behind NATs or a tunnel each send to the other and both NATs open. Where a program on it welcomes
strangers and it knows nothing of this one, it dials only the address the coordinator saw and private
ones, so no stranger has it send packets to somebody else's, and it calls the web address of a key only
where it keeps that key (the seat's own first, else what the key tells). A key may also be given addresses besides
its seat's (`Halo::peer_at`), all dialed at once and standing until others are given or their holder lets go;
an introduced private address written beside a public one it dials only when
that public address shares an IP a direct link has seen it leave from (any
port), for then both sit behind one NAT, which need not carry a packet back to
its own outside address, and the address names a host on its own network; an
introduction holding no public address is what the coordinator itself saw and
is dialed whole. Where that fails the relayed link
stays. A dial counts at the end that dialed once the far end has said its first word over it, for one
that turns the key away does so after the handshake looks done to the dialer; each introduction dials anew, so a
phone turned away a moment before it was let in tries again on the node's own word.

A link goes between two addresses, and a computer or a phone that moves to another network has left
the one it went from. A link's own address here is the one this computer had as it came up, so one
that counts only after a move is left with the others. Each end hears its own system say that its routes changed, and dials again, at
once, whatever it held from an address it no longer has, or had dialed from one its packets no
longer leave, asking the coordinators for an introduction from where it is now, and starting over
any dial under way, which would else wait out its own silence (a host that let its coordinators go
while it was linked hears `Halo::strayed` and names them again); the other end hears that ask, sees
it name another address than its link has, and dials too. What it held from an address it no longer
has carries on until the far end says that it holds the new link, which its `Seen` does and its first
word does not, and is closed then, so a phone that was
only between two networks loses nothing, and what was being opened over it goes on over the new one.
A computer that only sends from another of its addresses, as IPv6 has it do about once a day, ends
no link: one the far end dialed goes on answering from the address it came to, and one dialed from
here is asked at once whether the far end followed, and goes on as it was when that answers. An ask
is over once a direct link is up and not before, so an answer given while this end asks too says
that it does, and a link to a coordinator made later says it without asking again. A link carries
a word again only when it has changed, so two ends that both ask hear each other once and fall silent.
An end that still holds a link asks for nobody. It only answers an ask, and dials where the ask came
from. The moment its last link to a key it keeps goes, it asks for that key itself, though it answered
before and though a dial is under way: the far end may have let it go by then, or be somewhere new.

A way also ends with no system saying so: a router that starts again, or is given another address,
forgets which packets are for whom, while the computers behind it keep the addresses they had. So a
link counts only while its far end answers. QUIC probes for what goes unanswered, and a link that
left three probes in a row unanswered is silent (`quic::Silence`), within a second of something sent
over it on most ways. Another is then dialed and asked for beside it as for a link left behind. The
silent one carries on meanwhile and counts again the moment it answers, so an outage of a few
seconds ends no stream. A dial that comes up while a link is silent asks that one once more before
it says its first word, and is let go where the answer comes before the far end's own first word:
neither end counts it yet, so nothing runs over it. Once it counts it stays, and so do both where
the silent one answers after that. One that stays silent while the far end answers over another that
counts is closed, and what was being opened over it goes on over that one. Only something sent finds
a link silent, and one with nothing to say says a keep-alive every ten seconds. As the routes of a
computer change, each of its links is asked at once, for a way that went and came back the same, as
over a sleep, leaves no trace in what they say then. And as any link falls silent, those to the
coordinators are asked, since the router on this side may be what changed, and a coordinator passes
an introduction on only over a link that still leads here.

A program placed with Lane keeps keys of its own with `LaneAsk::Keep`: the peers it
names, each at its halo address or with none, and the coordinators those peers meet
at, held for the placement's life and replaced whole by its next Keep. A node links to
each held coordinator as to its own network's, asks it for introductions to the keys
it keeps and takes its introductions as a listed coordinator's, so two networks that
list different coordinators meet at the one a link names, and a peer kept with no
address is reached by the punch, or at the web address it tells.
A `LaneAsk::Open` that nobody answered is refused as `away` where the peer's computer is
gone as far as anyone can say: a coordinator this node reaches says it holds no link to
it, and none says otherwise. It goes by what they said last and waits for none of them.
So a program tells a computer that is off or asleep from one that is on and only not
reached. That one, a far end that refuses the stream, and a computer no coordinator told
of are all refused as `wrong_state`.
A node whose halo program does not answer `Coordinators` keeps the coordinators
it has.
A computer that other networks' computers meet has to take one it has never heard of, since a
relay of a network not linked yet knows only its key and comes the first time by a coordinator.
So for the life of a placement that said a Keep, even one naming nobody yet, its halo lets in a key
the admission does not know all the same, and so tells it where that computer is; no other halo
does. crosspond says Keep on the halos its network named for it (`Halos`) and nowhere else. A node whose admission turns an introduced key down says so to the coordinator
(`Decline`), which tells it on each link that key asked for the node over (`Declined`),
so the asker's `sought` ends naming it. Where the node then asks for that key itself, as one
that let it in since does, the key says first that its old ask is over and then where it is:
the node kept nothing of what it turned down, and a coordinator passes on no word that reads
as the last. A node says that it turned a key down only where its chain answered for it: a key
it could not read its chain for, as while it stops or has no room for the ask, it leaves
unanswered, and it publishes the state it opened with before it links to a coordinator. A
coordinator or an asker of an older build skips both words, and the asker then waits as one
not answered yet. An asker whose own socket is gone, as a phone's may be after sleep, knows
nothing of its coordinators: its `sought` names none, and `endpoint_lost` tells it to set out
anew.

A
membership move closes the node's links to each member it unseats before it
returns, so whatever reconciles on the move reads them gone, and a link the
node dialed to a key unseated meanwhile is closed as it arrives. On
the live lane a node says whom it speaks for: `AnnounceFor` and `SubscribeFor`
carry what proves it, the client's own session proof, made for that member and
this chain; a linked network's validator's signature over the guest it carries;
or, for a session's room, nothing more, as the `sessions` role names the member
its leader. It asks for a track for each of its subscribers and says when one is
gone: the publisher's node sends it the track once, for as long as one of them
may hear it, and counts those that may. The plain words, `Announce`, `Subscribe`
and `Count`, carry no proof. They are what every node read before there was one,
and what a node says still of a guest it holds no signature for. Every node
checks a proof and the room's grant itself, and takes a plain word as far as the
chain does not say otherwise: a key's own account; the room's program from its
leader alone; and anyone else from a member, unless the room's program names
nodes. A program names, beside an account's grant, the nodes the account's
clients speak and hear through there (`live-nodes/<room>/<account>`,
`abi::live::NODES`). In such a room a plain word is taken from those nodes alone,
and a session proof too: one binds the client, the member and the chain, not a
room, so on its own it lets every member a client signed in at speak and hear for
that key while it is seated and the key stands. So whether a changed computer
that joined by invite can speak or listen for another in a room is settled by the
room's program, when it names nodes, and by no other computer's update.

What a member says that nothing bears out yet stands unheard until a block does.
Each block that writes identity, a grant, the nodes, the links or the leaders
checks every track and ask again and ends those no longer borne out, and an
unseated key's tracks end with its last connection. A member that leaves the
membership ends every track it held for others at once, linked or not, and
speaks after as an unseated key, for its own account alone. Two nodes read the
block that seats one of them a moment apart, so it may speak as a member before
the other has seated it, and is heard as an unseated key. The other lets go of
that control stream as it seats it, and the member says everything again on the
one it opens next.

Nodes of any two builds hear each other. A node opens its control stream to a
peer as `LaneMeta::Proven`. A peer that reads proofs answers one byte; one that
does not know the stream lets it go, with an `Unheard` or without a word, and is
told the same in the plain words on a `LaneMeta::Control` stream, until its link
comes back or it opens a `Proven` stream itself. A session carried to a linked network is asked for the same way,
under `Carried` and then `Guest`. The leaders come from the list
of `Read::Sessions` the sessions worker keeps up with the blocks, so no `sessions`
program has to be Set first. A message a node does not know it passes over, and
says so in an `Unheard` that names the message's request.
The live lane opens streams to seated members alone, so an
unseated key's tracks are heard of but not fetched over halo, and it is
pushed none: apps reach live over `/v1`.

A member whose `address` is `ws://` or `wss://` also carries halo on its
`--http` socket: a member that does not reach it over UDP opens a WebSocket
at `/v1/halo` there and runs the same QUIC inside it, with the same node-key
admission and lanes. The link ends with its WebSocket: each end logs at `info` that
halo lost a link to a member, with how the WebSocket ended, and one that keeps a
link to the other dials again. Over that link each side tells the other where it is
reached directly: the IP `GET /v1/seen` answered, asked of every member's HTTPS address at
once, the first answer taken and the rest let go, as they all are once a direct link says the address (Cloudflare's
`CF-Connecting-IP` when the request carries it, else the TCP peer) with the
port it bound. Once a direct link is up each end says the address it sees the
other at, and a node tells what its open direct links see in place of that guess, each
counted until that link ends: an
IP they see at two ports is told to no one, and an address seen from inside a
private network is not counted. Beside that it tells its own IPv6 address and the port its router
opened at the door, or, where none was, the door's own port at the outside address, which is right
where a person forwarded it by hand. Both then dial those addresses at once, which most home
routers let through, so a node behind a router or a tunnel needs no port
forward. The direct link is preferred, and the relayed one closes once it is
up, its WebSocket with it, even while somebody still holds a stream that link
carried. Until then a node goes on dialing directly beside it, and once no link to the member
stands the dial under way takes the relay as well, without waiting for its direct dials to
fall silent. Behind a router that maps each remote apart (symmetric or carrier-grade
NAT) the punch fails, and the node is reached at its door where both ends have IPv6 or its router
opened a port; else halo stays on the relayed link. Some carriers keep a phone at one port and let
anyone in there, yet lose what the phone sends to an address that sent to it first. An introducer tells
the far end of an ask before it tells the asker where that end is, so the far end's dial comes first and
the punch fails for an asker that knew no address. One that knew it before it asked, as the member itself
said at an earlier connection (`GET /v1/whereabouts`), dials it there while the ask is still under way
(`Halo::peer_at`), and gets through. Where both ends are behind such a carrier, one of them always
comes second. Two keys with no
`ws://` or `wss://` address that keep a link to each other, members or peers of
a linked network, learn where the other is reached from a key both keep a link
to. A node tells its address to every key linked to it, seated or not, and
dials a key it does not keep only at the IP that key's WebSocket came from.
That IP is the socket's own peer, never a header: a node whose WebSocket
arrives through a proxy or a tunnel sees the proxy there, so a key it does not
keep stays on the relayed link, while the keys it keeps punch through as
before. A key asked to answer an introduction answers each ask afresh, whether
or not its address moved and whether or not it holds a link to the asker: a key
asks only while it holds none, so an app killed without a word and opened again
is answered while its dead link still counts as open here. Where the ask comes
from another address than the direct link's, the asker is dialed there at once,
and the link it left carries on until it is found silent or ends by itself. The key asked for asks for
nothing then, since its answer says where it is. Only an ask that is not the
carrier's last word over again tells that a link was left: a carrier says each word
it holds on every new link, and one of an older build holds an ask for as long as it
runs, whatever became of the asker. A link inside one private network goes between
addresses neither end says of itself, so an ask never names them.
The `/v1/seen` answer is not authenticated: someone on the path can rewrite
it, and the member then tells a wrong address. That costs reachability, not
data. Its members' direct dials miss and it stays on the relayed link, while
node keys still decide whom a dial reaches.
`--halo-egress` caps the bytes per second a node sends over halo;
without it the node sends as fast as the path allows.
`--halo-inbound-streams` is how many streams linked keys open to the node wait
for it to take them; past it the node takes no more until one is taken.
Each end of a link lets the other hold 100 streams open at once to begin with
and doubles that whenever the other holds half of them, for as long as the link
lasts, so how many streams a key already holds never keeps it from opening
another. What the other sends and this end has not read is bounded for the link
as a whole, at the bytes the first 100 streams may hold, however many are open.
One message two linked keys say below the lanes is at most a lane table with one
lane a number, and the control stream ends at a longer one unread. A coordinator
answers each ask for a key it holds no link to on the link that asked, and reads
the next ask once that answer is on its way. When a key it passed an ask on to
lets go of its last link, it answers that ask the same way, so the asker learns
at once that no one is there. The asker goes by the word that came last: its `sought`
says that no one is there even while it still dials an address the key was introduced at
before, or was given (`Halo::peer_at`). It goes by what came over the link it holds to the coordinator now: one linked anew
is asked again, and until it answers over that link nothing is said of the key. Of what a
key says to another a coordinator keeps the last word
alone, and for a key with no link only an ask, until the asker takes it back or the
last link it came over ends.
`--halo-datagrams` is how many datagrams from linked keys wait for the node to
read them; past it a datagram is dropped.

Three more `run` flags set how much blob work a node takes on at once.
`--blob-serves-in-flight` and `--blob-gatherers` are the blobs it sends to
members and gathers from members together. `--blob-backlog` is how many
members' blob requests wait for a send; past it a request is refused.
The live relay keeps one table, and what a session or a peer's stream sends
reaches it a message at a time: its reader takes the next once the table has
handled the last, which holds that sender back and no other. What the node
itself says to the table (a block's writes, a session's end) never waits.
The relay's queues are `run` flags too: `--live-session-inbound` and
`--live-session-outbound` are the messages waiting for one client session's
loop and for its connection (a session that far behind is closed),
`--live-group-queue` the objects waiting for one group stream's writer (past
it the group is dropped short), `--live-peer-queue` and `--live-lane-per-sender`
the lane items waiting for one peer's writer and the datagrams waiting per peer.
`--live-linger-ms` is how long a
closed session's last message gets to reach the client before the connection
is closed under it. A member answers every stream's hello with one byte,
taken or why not (`no_lane`, `critical_unseated`, `unbound`, `backlog_full`), so a stream it
refuses fails at its open, and a halo refused so asks its linked members once more which
to go through before it closes the connection (§ The node API on a halo's computer). Only a lane
whose work has a limit, the blob lane or a program's, answers `backlog_full`. The halo lane and the
live lane take every stream that comes, however many come at once: whoever was refused there would
ask again only once a link changes or there is more to say, and neither comes of there being room
again. A node's
halo holds the streams that arrive while the node starts and answers none of them until the node
has bound its lanes and runs their servers, so a halo linked to a starting member is answered by
what it serves, never refused a lane it is about to serve; a halo node's plane answers each
stream as it arrives. `--query-fuel` is the fuel one query this node
answers off the chain may burn (`/v1/query` and the node's own reads), the queries it makes
included; past it the query is refused as a `trap`, "the run spent its fuel". Frames never
take it, nor does a read a program asks through `$reads`, whose answer goes on the chain: both run
on the network's limits. Without it such a query gets what a frame gets, and burns
what it will on a network without limits; a standing one is capped there too
(`/v1/watch`). As each epoch ends the node logs one `query_fuel` line
(`ducktape::query`): how
many `/v1/query` asks it answered over the epoch, how many ran out, the most fuel one burned
and its program, and the p50 and p99 as the power of two at or above them, the measure to set
`query_fuel` from. `ducktape run --help` shows each default and its
`node.toml` key.

Halo carries lanes, each a named kind of traffic (blobs ride `ducktape/blobs`). The halo
role's program holds the lane table: each lane's name, the id its streams and datagrams carry
on the wire, the highest class it is served at, whether it is served, and whether it is pinned.
A node reads the table at start and again after any block that writes it or swaps the halo
program's code, so every node changes lanes at the same block. It installs the lane table
and updates the member seats before its status, tips or change streams announce that block.
It does the same before announcing a state it re-adopted. Only the validators' vote
changes it (`ducktape vote role halo <op>`, a `halo_contract::Op` (programs' halo contract)): it opens a lane at the next
id, sets a lane's class or pauses it, or closes one; an id is never handed out twice. A lane is pinned only at founding, and no
vote pauses or closes a pinned lane. Pin `ducktape/blobs`: a node fetches the blobs a block
reads over it, so a vote that paused it would cut a node off from the very block that undoes
the vote. A stream is served at the lower of the class it asks and its lane's cap. A stream
already open when its lane is paused or closed runs on. Every node binds `ducktape/egress` at
start, for egress halo nodes (above); it carries streams once a vote opens it. So does
`ducktape/crosspond`, for the crosspond relay (above), opened at class `Member`.

Live tracks: the relay in every node (`crates/noded/src/live/`) lets a desktop
client publish and subscribe to tracks of a room off consensus, in what the
room's program granted its account under the `live` table, over QUIC on a UDP
socket of its own (`run --live 0.0.0.0:9200`, ALPN `ducktape-live`, the node
key's certificate) or the WebSocket `/v1/live`; nodes carry a track between
their clients over halo's lane `ducktape/live`. A client of a network that one open crosspond link
here goes to proves its key here with the hello naming that network's chain, and this node carries
its whole session over the lane to a validator the link trusts, which takes it only from a key
its own link to this network trusts, with that key's signature over the user it carries, and runs
it as the account its identity issued that user for the link (`identity::Query::OfForeign`): a room lets that account in by its own grant row, never
by the `*` row. Each end reads again on a block that
writes a row its last answer was read from: the session ends once the link closes or stops trusting
the carrier, or the client's key no longer acts as its account at home. `GET /v1/live/port` names the QUIC port, or
none without `--live`, and then clients take the WebSocket. A handshake and a session last until the
client ends them, its connection ends or the node goes away; neither has a deadline, and a session
holding nothing stays open. The node looks up whose key a handshake proved in that key's turns
(`noded::turns`, below), and lets go of a client that says anything before it is answered. A node going away says `GoAway` to every session and every handshake, and
the client dials again once the node answers it; the message's `in_ms` serves older clients alone.
The last message of a session, that `GoAway` or a refusal, is waited for until the client has it, at
most `--live-linger-ms`: on QUIC until the client acknowledged it, on a websocket until the client
answered the close.
The clocks a client must honour are the
connection's own, `live-wire`'s `KEEP_ALIVE` and `IDLE` (a connection silent that long is closed, on
either path). The node
pings a websocket every `KEEP_ALIVE` too, so a browser, which cannot send a ping, keeps its
socket open by the pongs it answers. A websocket, or a session carried over the lane, is one
ordered stream, so the node writes it as QUIC's streams would let it through: control first,
then each track's newest datagram, then groups by track priority; a group a newer one of its
track supersedes is cut short (ended `Cut` if any of it went out, skipped whole if none did), so
a slow socket falls behind by groups, not by seconds. Its groups are admitted as a QUIC client's
are (`live/groups.rs`), and more control than `session_outbound` waiting closes it as behind.
The node says why it closes a connection in the close itself, QUIC's or the websocket's, as one
word: a client built before a word reads it as any other close and connects again. A message of a
kind an end does not know is skipped, and refused as `unsupported` when it is a request. A client
built before that rule ends every request it holds on the first message or word it has no name
for, and the node can't tell which client is one, so a new message or refusal word is said only
in answer to what such a client never sends, for as long as one is in use. A grant row this build
does not read lets nobody in: the client hears `not_granted`, the node's log `grant_unreadable`.

Sessions: a room's program declares a room's session to the program bound to the `sessions`
role (`abi::session`, `program::session::declare`), and a member node runs it off chain from
that program's own code (`crates/noded/src/sessions/`). The node reads the role's list of sessions
in pages once when it starts (`Read::Sessions`), keeps with each page what it was answered from
(`host::ReadSet`), and reads a page again only once an applied block changed some of that
(`sessions/listing.rs`), so a room nobody plays in costs it nothing. An open one is claimed by each
member in its turn (members ranked by sha256 of program, room and key, one commit period a
place), and the one the role names leads it. The leader runs the code in its own process,
`ducktape session`, confined by the sandbox to its folder under the workspace with no socket,
spoken to over its stdin and stdout (`session::wire`), and only while someone is in the room. It opens a session of its own on the relay as the room program's account
(`Relay::open_local`), takes each player's `session/input/<account>` track (each input signed by
a key of that account over its view's statement, or dropped), stamps it with the
tick its clock reads, runs it and publishes the signed `Preconf` on `session/state`, opening a group
with a signed `Keyframe` on start, when a subscriber comes and when the next update would pass the
relay's group bound (`MAX_GROUP_BYTES`); an update longer than an object (`MAX_STREAM_OBJECT`)
goes as `Update::Part`s in a row. Every `commit_every` blocks it commits the ticks it ran with
their log as a blob, as many as one block holds and the rest next. The leader checks that a key is
its account's as it takes an input, and the role checks that it was at some height since the commit
before, so a key that leaves an account undoes nothing it signed before. A room nobody is in writes
nothing: its leader keeps it with no claim, and once the lapse is over another member listens on the
relay for a player, taking the room when one comes and the leader does not answer within a commit
period.

An input's number is a tick: one more than the last the player heard, or than its last input's
number, whichever is later. The room's own code judges it, and the leader, the role and the members
that check look at no number, so a room goes on with the apps it is played from whichever build
leads it (an app that counts its inputs from zero is still about). A room that takes a number only
if it is no lower than the tick the player joined at, higher than its last and no higher than the
tick that runs it, runs an input once and none signed in an earlier stay, and need keep nothing of a
player who left. An input a player sends before it hears that it joined may carry too low a number
and does nothing, so a view says a held intent again once it hears its `Joined`, and after a new
state.

A node stops leading in one of two ways. Interrupted (the relay closed, the code moved),
it sends `Release` and any member may lead at once. Failed (the room's code
or history is gone or refused, its program holds no account or grant, its state is past a group
or a block, the role refuses its commits), it sends `Fail` with a word of `abi::session::unled`
and a sentence, which the role keeps for readers, and does not try that code again until the
room is opened again (its row's `since` moves while nobody leads it) or a node commits to it. Each
member finds out for itself, so no one node closes a room for the rest. `Fail` and `Unsigned`
began at `abi::version::Version::RoomFaults`, and a network's own `sessions` may know neither at
any version. So a node sends `Release` where the version is older or the role refuses `Fail`, and
where the role refuses `Unsigned` it goes on to replay the commit, as before either act was there.
A node whose claim the role refuses asks again once the role writes the session, or once the node
is a member anew. Anyone settles a forged tick (`Settle`, which the kernel replays, from `Version::Prepared`
only with the code the room's program runs or ran just before, so a forgery stands once that program
was upgraded twice since) or an unsigned input (`Unsigned`): the node is barred, the commit and those after it are voided, and
the next leader commits them again first. So that a forged tick can be settled whatever its leader
ran, from `Version::RoomBounds` an input that would grow the state past `abi::session::STATE_BYTES`
changes nothing, and neither does one that comes once its tick spent what one input may: a block
carries the state any tick starts from, and a frame replays the tick. An honest leader meets neither
bound: it runs one input a tick, and stops once the state is past `MAX_GROUP_BYTES`, which is no
more. A node that took one unsigned input is believed for
none, so its range is committed again with only who joined and left (`abi::session::again`), and
a leader looks for one in every voided log first, so it takes nobody's made-up input for its own.
Every other member checks each standing commit it did not make: it verifies each input's signature
(on a commit that landed under `RoomFaults`) with `host::serve_crypto`, the verifier the role's own
check ends in, so the two never judge one proof differently; replays the log blob in a confined process that
runs while there is a commit to check (`session::wire`'s `Replay`), and tells the role of the
first input no key signed or the first tick whose root differs, with the state that tick ran
from, until the commit is settled. It keeps the number of the last commit it passed, and the block that one
landed in, in the workspace (`checks/`), so a restart goes on from there. The role may let a whole
room go and hold another by the same name later, whose commits count from 0 again: where a commit
of another block stands in the place of the last one passed, or none does from there on, the
checker starts over at the first. A fault of its own (no process, a blob
not here yet) passes no commit: it looks again at the next block, in an ended room too. It passes
over, saying so, only what no member can settle: a commit whose log or code the network does not
name, a log that does not decode, code that does not load, and below `Version::RoomBounds` a state
longer than a block. A
validator tells the role how far it disputes no commit (`Checked`, from `Version::Growth` on), once
it checked as many since it last told as there are validators, so a commit costs the chain about one
such act however many validate. What more than two thirds of the validators passed is settled for
good: the role takes no dispute of it any more and lets its log and code go, save the last commit
and those still to be committed again, which the next leader starts from. When the room's code
moves, the leader ends its lead and the next one rebuilds the committed state with
the code that made it, then runs the new code from there; ticks not yet committed are dropped.

```sh
ducktape run --listen 127.0.0.1:9000 --http 127.0.0.1:8844 --halo 0.0.0.0:9100   # the tunnel serves https://b.example.org from 127.0.0.1:8844
```

## Run compute work

Compute is the extension program `compute` (programs
`crates/app/compute`). A halo node offers itself by holding a
placement of compute's halo code with the `process` grant, and the node's owner
sends compute `Offer` for it: the host folders a run may `read`, its
`toolchains` (a name and a folder the host holds) and the TCP ports a run may
`connect` to. A run is a compute row (toolchain, command, env, inputs,
workdir, keep, labels); compute hands each run, one at a time, to the next
offering node in turn whose slot's terms take its labels and whose offer holds
the toolchain it names, and it waits queued while none does. The guest follows
the runs compute hands its node and its slot's terms row in halo; each time it
reads those terms (as the slot loads, and as they change) it sends compute
`HandOut`, which hands out what still waits. Nothing counts cores or memory: a
run asks for none, and the host runs every run it is handed, beside the runs
it already holds, so its runs share the computer. A run the computer cannot
hold fails on its own, as its log says. The guest hands each run to the host
as one `process` `Steps` ask, once `process.takes` names it: the files to place
in the run's tree, the steps to run there in turn, the cache lines each step
sees and the folders to keep, with the offer's confinement. Compute's guest
turns a run's inputs into those places and steps (programs
`crates/app/compute`), so the host knows no input kind, fetches
nothing and builds no path of compute's, and the host evicts no run. A halo
reads once, as it starts, whether its computer runs confined work: either
Seatbelt on macOS or, on Linux, a kernel that confines a run with Landlock and
seccomp (Linux 6.7 or later), `bwrap` that gives a run its own `/proc`, before
Linux 6.12 `pasta` that gives it its own network, and a cgroup for runs apart from
the halo's. From Linux 6.12 on Landlock's scopes keep a run's signals, and its reach
for abstract Unix sockets, inside it; before, only processes and a network of its own
do. Until those hold, it does not accept the
`process` grant: it tells halo so and logs each that is missing, halo places no
compute code on it, and it runs none placed before, so it is handed no run.
A shell confined to its folders needs the kernel alone, not `bwrap`, and
one with those scopes, since it runs among the computer's other processes. On a computer
whose kernel confines no shell the halo still accepts `shell`, for whoever its owner
lets reach everything there, and tells halo why it does no more of it.

Every run uses the operating system account that runs the halo. An operator
who wants a separate account runs the halo there. A `Steps` ask's lines name
cache lines, not a host identity. The halo neither
manages accounts nor changes ownership or grants access to parent folders.
On macOS Seatbelt confines the command, on Linux it runs in its own namespaces. On
macOS it reads the preferences of no app (`defaults read` answers none), but one thing
there stays in its reach: the arguments and the environment of every other process of
that account but Apple's own (`kern.procargs2`), since the kernel asks for the account
alone and Seatbelt has no rule for it. The halo hands no process it starts a secret by
either. A secret somebody gives a program so is read there: the password in
`DUCKTAPE_PASSWORD`, for as long as `ducktape mcp` or the bridge runs with it under
that account, though not the wallet file it opens, which stays closed. The keeper ends
the run's process group on exit or stop. This is not a sweep of the account or of
processes that left the group. When the keeper signals the end of the run, log capture
drains the bytes queued when it hears that signal, without waiting for such a process
to close an output pipe.

A run writes only its own tree, its own copy of each cache line its steps
name (which the line keeps only when a step writes it back), and the
folders its computer's operator opens to runs, which it also reads:
`opens` in the halo's `halo-node.toml`, a list of absolute paths the halo
reads as it starts and adds to the confinement of every run it starts. No
placed program names them, a file that lists none opens none, and one that
lists a path that is not absolute stops the halo as it starts. They are the operator's own word, written by hand
on that computer, so neither the owner's row nor what a node keeps there limits them. On macOS, runs
and the host's other applications have the same OS user temp and cache
locations (`getconf
DARWIN_USER_TEMP_DIR` and `DARWIN_USER_CACHE_DIR`). The account fixes them,
and no environment variable moves them for Apple's own tools: Foundation and
Xcode write there whatever `TMPDIR` says, so a run that archives with Xcode
fails on a computer whose operator has not opened them. An operator who opens
them shares them: every run the halo starts reads and writes what the
account's other programs and other runs keep there, and the halo does not
clean them at the end of a run. A run reads the offer's `read` folders alone, or, where the offer names
none, the folders the computer's own programs lie in (`sandbox::system().read`), which core names for
each platform. What an offer names, its toolchains too, is held to the folders the computer's owner gave
compute, as an env's paths are (above), and a run that names another is refused before it starts. On macOS it reads beside either the developer tools of the system's own commands (below). Every run
it accepts sees them; keep private data out of them.

The host runs each run in a folder of its own under the placement's folder
(`compute/runs`, which it clears before the first run it starts, so a folder a
killed halo left is gone; a run's folder and tree go as its run ends, whether its
log and out were kept or not). The host opens the run's log before the run asks
its node anything, and the log says each thing the run waits for as it begins to
wait: first, only where another run holds its first line's seat (below), that it
waits for that run to end, then that it asks its node which chain this is and
where its members answer, then, where it names lines, that it lays them from the
cache, which waits for room on a full disk (below). A run handed no node
(`DUCKTAPE_NODE`, below) says there that it has none and why. The folder holds the run's log, its `steps`, which of them goes on now (`step`), and, unless its
first line seats it (below), its tree. The host writes each of the ask's
`places` into the tree at its path (one blob's bytes, chunk blobs' bytes
joined in order, or bytes the ask carries, executable where `exec` says), then
runs its `steps` in turn into the one log, each with its `argv` in its
`workdir` beneath the tree, and the first that fails ends the run with its
exit. A step's process group ends with the step, before the next starts; on
Linux so does its pid namespace, so nothing a step started outlives it, while
on macOS a process that left the group is not swept (above) and can outlive
its step. A step sees the tree at `/compute`, and at `/compute/<at>` each line it
names, writable only where it says `writes`; a line it does not name is an
empty folder there. Each name a step `lend`s is a link to the halo's own program at
`/halo/lent/<name>`, first on the step's `PATH`, so a step runs the halo as
`git-remote-duck` with no host install. The host refuses an ask with no step
or a step with no `argv`, a path holding a `..` part, a line index the ask
does not hold, a line name that is empty or named twice, a place inside a
line's `at`, a lent name that is not one plain part, an `env` name that is
empty or holds `=` or NUL or a value holding NUL, and a toolchain the offer
does not name. Every path the host itself resolves in a tree (a place, a
workdir, a line's `at`, a kept folder) is refused where any part of it is a
symlink, so nothing a step plants leads the unconfined host out of the tree.
The host tells the guest `Placing`, `Running` and `Keeping` as
the run moves; a stop from the guest ends the running step's whole process
group.

On Linux the halo and its runs live in sibling cgroups of one delegated to it.
Installed as a service, that is its service's (`Delegate=yes`, which
`halo service install` writes), and the service starts the halo in the `halo` leaf of
that cgroup (`DelegateSubgroup=halo`, which `halo service install` writes too), so its
cgroup holds no process of its own once the halo runs. A new halo starts even while the
keepers of an earlier one still run in `keepers` after a restart or a crash. For that the
service undoes the split below after every end of the halo and before the next start:
`halo service install` writes `ExecStopPost` with the halo's own program and `unsplit`,
which turns every controller off in each halo's group in `keepers`, in `keepers` and then in the service's
cgroup. From version
258 systemd starts a service's process in the service's own cgroup before it moves it into
the leaf, and the kernel takes no process into a cgroup that hands a controller down.
systemd turns those off by itself from version 260.2, but only in the service's own cgroup,
and the kernel keeps on there what `keepers` still hands down. Until the new halo splits the
cgroup again, the keepers share the CPU by thread and nothing limits them, and of a run that went on
through it the kernel counts only the memory it takes from then on. A service written by hand needs the same
four lines: `Delegate=yes`, `DelegateSubgroup=halo`, `KillMode=process` and that
`ExecStopPost`. Started any other way (`ducktape start`, a shell),
a node's keeper, or a node or halo that serves without one, finds itself outside a `halo` leaf, and
`halo_node::delegated` asks the user's systemd for a scope with its cgroup
delegated (`systemd-run --user --scope --collect -p Delegate=yes`, tried once
with `true` first), a new scope at each start. systemd-run runs the process's own image again as the same
process, so its pid, descriptors and environment stay, under `lead`, which makes
the scope's `halo` leaf, moves into it and runs the line the process was started
with; there `delegated` finds the leaf and returns, as it does in each node that keeper runs. A scope, like a `--user`
service, lives as long as the user's systemd, which ends with the user's last
session unless the account lingers. `service install` and `ducktape start` turn
lingering on for the account they run as, which systemd lets an account do for
itself, and where that is refused they say so in what they print, as
`stops_at_logout`. Where the user's systemd gives no such scope
(none runs, or it may not take the process), the process runs where it started.
As the halo starts it makes `keepers` beside its leaf, turns the memory and cpu
controllers on for both and writes `max` to `halo/memory.min`.
The two weigh alike to the kernel, so the halo gets half of the CPU whenever it needs that much.
In `keepers` it makes a group named by its key, in which lies all it starts: each run and each
command has a cgroup of its own there. The group is held to what the computer's owner lends the
network (below), and `keepers` itself has no limit. The halo turns both controllers on for what lies in
`keepers` and in its group too, so the kernel shares the CPU between runs and not between
their threads: a run on one thread, such as the last link of a release, gets what a
run on thirty gets, for all it can use of it. Where systemd hands the halo no cpu
controller, the halo says so as it starts (`cpu_shared_by_thread`) and its runs share the CPU by
thread; where it hands it no memory controller, the halo says that too (`memory_undivided`), and the
memory of its runs is neither measured nor limited.

A halo that starts outside a `halo` leaf is in a process that is not its own to move, such as the
app's (`RunBy::Host`), where Chromium takes a scope for itself as it starts. It leaves that process
where it is and asks the user's systemd for a scope for its runs alone, by the same `systemd-run`
and `lead`, whose line is the halo's own program with `anchor`: a process that says which cgroup it
is in and waits in the scope's `halo` leaf until its stdin closes, as it does when the process that
asked ends. The halo makes `keepers` beside that leaf, and every run enters it as it would beside the
halo's own. All halos of one process share one such scope, each with its own group in `keepers`, so
their runs together weigh as much as the app beside them, and a halo that starts after its anchor has ended asks for another.

A new scope at each start would part what one halo runs: a run or a command that went on through the
restart stays in the scope it was started in. So a halo whose process is in a scope, or has one for its runs,
looks for its group in the scopes beside that one as it starts, and where runs of it go on in another and none
in its own, it goes on in that other: an anchor of its own keeps that scope's `halo` leaf, and all that this
halo starts enters the group there, which is counted whole and held to one limit. The other halos of the process
stay where they are. Where it can't have that scope, or runs of it go on in more than one, those left apart have
the whole limit once more until they end, and the halo says so (`runs_held_apart`). A service keeps its one cgroup
through every start, and joins no scope.

Each halo sends one process through `halo enter` as it starts. Where the user's systemd lends no scope, or that
process may not move into it, as from the session's scope a login over ssh is in, the halo runs no
confined work, and says so.

A cgroup's protection is bounded by
every ancestor's `memory.min`, so `halo/memory.min` holds only where the host
protects the unit too: a system unit with `MemoryMin=infinity` in a slice that
also carries `MemoryMin=infinity` (every slice up to the root). There the
kernel never reclaims what the halo uses. A `--user` unit, as `halo service install`
writes, or a scope of the user's systemd, sits under `user.slice` and `user@<uid>.service`, which only root
protects: the halo still splits from its runs and the kernel still kills a run
first, but reclaim under memory pressure reaches the halo as it reaches its
runs. Every keeper, of a run or of a command a program starts,
starts under `halo enter`, which makes itself a cgroup in its halo's group named by its pid, moves
into it and writes 1000, the
kernel's highest, to its `oom_score_adj` before it execs the keeper, so the
keeper and every process it starts (pasta or bubblewrap, or a shell's command)
are in that cgroup and are what the kernel takes first when memory runs out, never
the halo. On its way in each removes the cgroups whose runs have ended,
which the kernel refuses for one that still holds a process, and a lock on the group
keeps it from one another has made and not entered yet. Where the halo made no
`keepers`, as where it runs no confined work, every command stays in the halo's own cgroup.

A computer's owner may lend the network a part of it: so many hundredths of a CPU, so many bytes of
memory and so many of disk, each by itself or none of them (`abi::role::halo::Share`). The halo program
keeps it in a row of the computer (`SHARES`), which the halo reads proven as it reads its placements. A
computer without the row, or a kind the row leaves out, is lent whole. The halo holds to it what every
program placed on it starts, together, whatever goes on already included:

- The CPU is the group's `cpu.max`, by which the kernel makes what is past it wait, and the memory its
  `memory.max`, with no swap beside it. Files a command read count as memory too, and the kernel gives
  those back before it ends anything. What still needs more is ended by it, and a run that lost a part
  this way and did not pass ends `Errored` and says that memory ran out, not that it failed.
- The disk is what the caches of the halo's runs keep between runs (below), each counted once its program
  ran something since the halo began. The caches share it. As a run ends, a cache opens or the owner lends
  less, one pass at a time empties lines until all of them together keep no more, picked from the lines of
  every cache in the order in which a short disk empties one cache's: so what a program that ran nothing
  for long keeps gives way to one that works. No line a run holds is emptied, and a run may write past the
  limit until it ends: none is refused or ended for its disk.

What the halo does itself, such as running placed code, model calls and requests to the web, is not held to
it. A run reserves nothing of it either: runs beside each other share it as they would a whole computer.
A limit the kernel doesn't take is said in the halo's log (`share_unkept`). The halo tells the network the
most it can hold to of each kind (`lends`, in the op the halo program's interface names): the CPUs its runs
may take and the memory of the computer, or less where a cgroup above limits it, and the size of the disk
its caches lie on, which is the halo's own unless the owner mounted another at `compute/cache` in a placed
program's folder; none of a kind it can't hold to. It tells it once it is listed, after each time it told
which grants its computer accepts, and as another program is placed on it or taken off, whose caches may
lie on another disk. A halo program that has no such op, or refuses it, is told again as its code moves,
with no restart of the halo. On macOS there is no cgroup, so only the disk is held to a limit there, and a computer that runs no
confined work holds to none.

A placed program with `process`, `shell`, `confined` or `command` may ask what is in use (`Used`, a `process` ask, answered as an
`Open<halo::InUse>`): the CPU time all that this halo started has taken, the memory it holds with the files
it read told apart, what the caches keep and what a run could still write; and, of each run and
named command of the program that asks, the CPU time, the memory and the most memory it held. Each is read
from the kernel's own counts as it is asked, and nothing is read while nobody asks. The caches keep as many
bytes as their files say, and of no disk more than is taken there: one that compresses, or lets files share
what is the same in them, holds a file in less. What is free is told of the disk they lie on too. A run's keeper leaves
what it used in its folder as it ends (`used`), which stays beside its end. What a computer doesn't
count is none, never 0: without a cgroup that is all but the CPU time of a run that ended.

On Linux `run_cpus` in the halo's `halo-node.toml` keeps what the halo runs on CPUs of
its own. It is a CPU list, such as `run_cpus = "6-27,34-55"`.
Every run and every command a program starts takes those CPUs: a keeper as it goes through `halo enter`, and a
command that ends with the halo as it starts. A file call is the halo's own work. A
`halo` process keeps its threads on every other CPU it may use, or on all of them
where the list leaves none. A halo in another program's process (a node's own, or one
under `RunBy::Host`) stays on the CPUs that program gives its threads, and its
`run_cpus` still places its runs. A process sets this for itself, so it needs neither
root nor the cpuset controller, which systemd does not hand a `--user` unit by itself
(without it, `AllowedCPUs=` there does nothing). So it holds with no cgroup and no
bubblewrap too: a halo that runs no confined work still starts its commands on
`run_cpus`, and one started on fewer CPUs (`CPUAffinity=`, `taskset`) still starts its
runs on theirs. Beside a node with `block_cpus`, the list leaves out those CPUs and the
second threads of their cores: the one above is for a computer of 28 cores, whose CPUs
28-55 are the second threads of 0-27, and a node with `block_cpus = "0-5"`. The halo's own
threads are then on the cores the blocks are made on. `CPUAffinity=` in its unit moves
them. Take the CPUs it names out of `run_cpus` too, or the halo shares them with its own
runs. Even then they are no cores of its own: the node's other threads and the rest of the
host still run there, and the halo may wait for them. The second number of
`/proc/<pid>/task/<tid>/schedstat` is how long a thread has waited for a CPU, in
nanoseconds.
Without `run_cpus`, a run takes the CPUs its halo has. The halo reads the setting as it starts: a run already
going keeps the CPUs it started on, and a CPU this computer does not let the halo use
stops the halo.

Each run starts inside bubblewrap (`bwrap` found on the host's `PATH`), started
from `/` with no environment at all: in a session and in user,
pid, ipc and uts namespaces of its own, so a signal to its process group or to every
process ends nothing outside it, and a mount namespace that binds only
the folders the run reads, the halo's running program (each program the halo runs as
copies itself into the placement's `images` once, so a halo that became a voted core
shows that core though its process is the same; the copying is done by a child that
first drops every descriptor it inherited, so no descriptor crosses between it
and any other child the halo forks meanwhile and neither file is busy when it
is run, and hard-linked into the run's folder, seen at `/halo/image/halo`) and the run's tree, dying with its keeper. The
libraries that program started with from its own folder, as the app does with `libcef.so`, are copied and seen
beside it, since the dynamic linker looks for them there (`$ORIGIN`): so is it wherever the halo shows its
program, to a run, to a confined file call and as the `ducktape` a command is lent. The run sees its tree at
`/compute` whatever its folder on the host, so a Unix socket's path beneath
them stays well inside the length a socket's name allows. Its `/proc` (of its own pid namespace)
and `/dev` are its own, so a `read` path beneath either is never bound over
them. Inside it `halo confine` sets Landlock and seccomp and execs the command
with exactly the environment below, which the host writes to the run's `env`
file (mode 0600, bound read-only); nothing a requester asks for reaches
bubblewrap or `confine`, and an `env` name holding `=` or NUL, or a value
holding NUL, is refused. A confined run starts only on Linux.

Where `pasta` is on the host's `PATH`, bubblewrap starts under `pasta
--config-net --quiet --foreground --no-map-gw --no-udp -t none -u none -U none
--dns none -T none`, so each run has a network namespace of its own: its own loopback, a
copy of the host's address with a TCP route out through pasta, nothing
forwarded in or out, no gateway address mapped to the host's loopback, and no
UDP carried off it. Each of `-t`, `-T`, `-u` and `-U` is named, since
pasta defaults one left out to `auto` and exits refusing UDP forwarding beside
`--no-udp`. A run handed the halo's own API as its node (below) has
`-T <its port>` in place of `-T none`: that one port of its loopback is the
host's. There
a run may bind and listen on any address, and its UDP is its own: it binds,
connects and sends to any address and port, and a datagram reaches only the
namespace itself, so nodes a run starts side by side reach each other at the
host's address. So that it reaches its own TCP listeners, it may also connect
to the ephemeral ports (`ip_local_port_range`), and since Landlock holds a
connect by port alone, that range is open on every address it routes to. Its `/etc/resolv.conf` names the host's upstream
nameservers as the host's resolver names them: the IPv4 ones outside loopback of
the host's `/etc/resolv.conf`, or, where that names a loopback stub alone, of the
stub's own list in `/run/systemd/resolve/resolv.conf`, with
`options use-vc no-aaaa`, since the namespace has no IPv6; no other server is
added and none is asked first. A host whose resolver names no such upstream
gives the run a `resolv.conf` with no
nameserver, and the run's log begins by saying it resolves no name and why, so
a lookup in it fails while the rest of the run goes on. Where AppArmor restricts unprivileged user namespaces, pasta needs a
profile allowing `userns`, as bubblewrap does. Without pasta a run shares the
host's network and binds nothing, and before Linux 6.12 none starts.

A step's environment is only `TREE` (its tree's path), `TMPDIR` and `HOME`
(both the tree's `tmp`), `RES_OPTIONS=use-vc`, `GIT_CONFIG_NOSYSTEM=1` and
`DUCKTAPE_NODE` (both below),
`DUCKTAPE_NETWORK` (the `<label>-<salt>` link id of the chain the halo's node
serves, its name salted with its genesis digest, so a step names forge's
repositories as `duck://${DUCKTAPE_NETWORK}/...`), `PATH`
where it has a toolchain or lends a name, on macOS `DEVELOPER_DIR` and
`SDKROOT`, its toolchain's `env` and then its own `env`, where `${TREE}` and
`${DUCKTAPE_NETWORK}` in a value read as those variables. A program's `network`
in its env is the name alone, never a link id. A macOS
halo asks
`xcode-select -p`, `xcrun --sdk macosx --show-sdk-path` and `xcrun --find clang`
once as it starts, outside any run, and hands every run what they answered:
`/usr/bin/git`, `cc`, `ld` and `ar` are `xcrun` shims for the tools in that developer
folder. So whatever Seatbelt confines, a run and an env's command alike, reads those tools as it reads
`/usr/bin`, with no word of the owner: the Command Line Tools' folder, or the whole app of an Xcode, as
its tools load frameworks that lie beside the developer folder in it (`crates/sandbox/src/seatbelt.rs`). A
developer folder that is neither the owner opens as any other. Using the selected toolchain
directly avoids a fresh lookup through the OS user's shared temp folder.
A cross build still finds its own SDK, since `cc-rs` and `rustc` pass over an
`SDKROOT` naming another platform's. A halo that finds no Xcode logs
`xcode_unfound` and its runs get neither.
Git in a run reads no setting of the computer it runs on: `HOME` is the run's
own, and `GIT_CONFIG_NOSYSTEM=1` keeps the computer's `/etc/gitconfig` out, in a
fully confined env too. So a build is the same whichever computer takes it.
`DUCKTAPE_NODE` is what the run asks for its node, which git-remote-duck does
before any node git's config names, so a fetch from forge and a `duck://`
dependency a build's cache lacks need nothing set first. A command confined less reads
the computer's git settings, and a `duck.<network>.node` someone once put there never
outranks what the halo hands it: on a network that answers its own alone, that node
would answer the command nothing. How this computer's node is
reached is its halo's to know, so nobody configures it, and a network none of whose
members names an address on the chain needs none for it:

- While the halo's link to the member it goes through is a direct one, it is the
  halo's own HTTP door (`--http`) on this computer's loopback, which answers the
  node API over that link. So what a run fetches takes the way the halo already
  found to its node, and follows the node wherever it moves; no address inside
  a house or a datacenter is on the chain or in a run's setup.
- While that link is relayed, or where the door does not answer at `127.0.0.1`
  (it is bound to another address alone), it is, as `http://` or `https://`, the
  first member's address that is a `ws://` or `wss://` one on a port `connect`
  lists. A relayed link is one WebSocket through a member's address, which the
  halo's own work shares, so a run opens its own there instead.
- While that link is relayed and no member names such an address, it is the door
  all the same, over the relayed link.

On a network that answers its own accounts and computers alone, a command that holds no key
of an account would be answered nothing, so each step is handed the door at an address of its own
(`crates/halo-node/src/attached/lent.rs`), direct or relayed: under it the door asks as this computer, with the halo's
pass and signature in place
of the caller's (`node_client::Client::asked_for`, `socket_at`), as far as the step's `Reads` go
(`ProcessAsk::StepsThatRead`): `Nothing` hands it no address and opens the door's port to it no more than any other;
`These` answers blobs and the queries, scans and changes of the programs it names, each by the names it had before as well, which no
other program can take, and what it asks of another goes on as the
step asked it where it signed with a key of its own, and is refused by the program's name where it did not. Its program list
(`/v1/programs`) holds what it answers the step, as a node's holds what that answers a reader: the programs named, by each of
those names, since git finds forge's code there by the name a link gives it, and what the list tells the step's own key where
it signed with one. `Everything` answers all of them, the whole list and `/v1/health` too. A code that asks by the older `Steps`, and a command in an env, has `Everything`. Its asker says what a step
reads, and the halo holds no opinion of it: in compute that is the program's rule, and the run's log ends with the programs its steps
read, so whoever tightens it can see what they need. A run asks where its members answer before it starts, and its
places are the halo's to read, so neither is a step's. The changes are among them
because a push follows the blobs program until its pack is held, and health because an agent
that looks after a computer starts there, and holds no key of its own in its shell. What is
asked so is no more
than any account of the network reads, but for a member's computer under read lists: a member
reads the node's own records whatever the lists say, so its commands read health there, which
holds names and times and nothing a program keeps.
Everything else under the address goes as the caller asked it. The address says whose it is (the command's folder in the
halo's home, 16 random bytes also kept in that folder as `address`, a run's step, and what it reads) and is signed with
the halo's key, so it stands after a restart, no command makes a wider one of its own, and
nobody but that command is told it: another program on the computer, or a page in its browser,
finds the plain door, which asks nothing as this computer. It answers while its command's keeper runs, a step's in that step's turn
alone, so one written into a log, or sent away by a library in a build, opens nothing once the command has ended. A server that a command starts and leaves
running reads the network by it no longer either. A halo from before told every command one path, for good:
that one answers for as long as a command such a halo started still runs (one with no `address` in its folder), and never after.

A run is handed its node whatever `connect` lists, since its steps fetch its forge
inputs from there. `connect` says what else it reaches: a run handed the door may
connect to its port beside those `connect` lists, and one whose offer lists none
(`[]`, or `null`) to that port alone. Only a run whose halo's door does not answer at
`127.0.0.1`, on a network no member of which names an address on a port `connect`
lists, is handed none. A fully confined env is handed a node by the same rule, but
for the port: where its ports lack the member's, that one is opened to it too.

The halo decides as the run starts, and a run keeps what it was handed: the
door's address is the same after the halo restarts, and it answers over
whatever link the halo has then. A restart cuts a fetch in flight, as a node's
own restart does. A toolchain's folder joins `read`, its
`bin` comes first on the step's `PATH` after the lent names (then `/usr/bin`
and `/bin`), and each `NAME=VALUE` line of its `env` file is set with
`${TOOLCHAIN}`, `${TREE}` and `${TMPDIR}` filled in, and `${WORK}`, `${OUT}`
and `${CACHE}` as the tree's `work`, `out` and `cache`, so the env files
machines keep read as they did. On macOS the folder `clang` lies in follows the toolchain's `bin`; the
folders a run reads decide whether it may read it. The run uses umask 077.
Its writable folders are its tree and the lines it writes. On Linux
Landlock also lets it write `/dev/null`, `/dev/zero` and `/dev/full`; read and
execute only beneath the folders it reads,
its own `/proc`, and `/dev/random` and `/dev/urandom`; connect only to the TCP
ports `connect` lists and its node's, on any host, and bind or listen on none
unless its network is its own (above); signal no process, and reach no abstract unix
socket, outside its run (before Linux 6.12 its namespaces alone hold it to these two);
reach, where the kernel's Landlock answers ABI 9 or later, only the Unix sockets
the run made itself; and make no socket but a stream TCP one, a Unix `socketpair`
(below ABI 9 only a stream or a seqpacket one, since an end of a datagram one sends
to any named socket the account may write to), a Unix one from ABI 9, a UDP one in a
network of its own, or on the host's network a UDP one where Landlock answers ABI 10
(Linux 7.2) or later, since a seccomp filter refuses raw and every other socket,
those below their ABI, `listen` outside a network of its own and io_uring, with
EPERM. On the host's network Landlock refuses that UDP socket a
bind, a connect and a send to any port with EACCES, so it answers interface
ioctls, as a JDK's `NetworkInterface` asks, and carries no datagram. Below ABI
9 the run's log begins by saying it makes no Unix socket. A run resolves names
over TCP: glibc does under `RES_OPTIONS=use-vc` where `connect` lists 53, and a
musl userland resolves none. A run the kernel would not confine is never
started.

The host keeps a build cache under the placement's folder in lines, each
named by the ask's `lines`, which a step sees at `/compute/<at>`; the guest
names them, so keeping one account's runs from reading what another's wrote is
the guest's (compute names each line by its requester). A step writes a line
only when it names it with `writes`. A
line keeps one layer, a passed run's folder, unchanged while it is the line's.
A run starts from a copy-on-write clone of that layer (`FICLONE` on Linux, on a filesystem
with reflinks such as btrfs or XFS; APFS `clonefile` on macOS), or from a plain
copy of it where the filesystem makes no such clone, such as ext4, which costs
each run the time and room of the whole layer; opening the cache tries a clone
and settles which. Its files go eight at once, since on a busy btrfs disk a clone
is a wait and hardly any work. A run that writes its line starts in the layer
before the present one, where the line still has it, and clones anew only what
the run between them touched: laying then costs what that run changed, not what
the cache holds. The line keeps that layer where the present one was laid from
it file by file, which `clonefile` does not do, and only until this halo ends. A
file counts as touched where its ctime, which no run can set, is no earlier than
the moment the copy was laid, by the disk's own clock; where its folder is
another than the one laid there, by its inode; or where its size or mtime
differs. A run that only reads its line never starts in that layer: no process
has seen it but the passed runs that wrote the line, while a reader's folder, or
the one of a run that failed, is dropped and never becomes what the next run
starts from. So a reader clones the whole layer, and so do a writer after one
that failed and the first writer of each line once a halo starts.
The folder these clones lie in is marked
(`FS_NOCOMP_FL`, which files and folders made in it inherit), so a disk that
compresses what it holds, as btrfs can, keeps what a run writes there as it is:
compressed, a file lies in pieces of 128 KB at most, and each clone and each
removal goes through every piece. A layer then takes the room its files say, and
is cloned and removed about three times as fast (task 2968). What was laid before
the mark stays compressed until a run writes it anew. Either is
a plain folder, in which a build renames, links and records absolute
paths as anywhere. Every writer sees the same path, and so does the rest of the
run's tree, so a path a build records into the cache that names its `work`, its
`out` or its `tmp` names the same place in the line's next run. On Linux each
run clones each line into a folder of its own that bubblewrap binds at the
line's `at` beneath `/compute`, so runs of one line run side by side. macOS
gives a run no view of the filesystem of its own, so there a line lends one run
at a time its `seat`, a folder at the line's own path holding the clone at
`cache`; the run's first line seats its whole tree at the seat's `tree`, with
each line it names linked at its `at`, while its log stays in its folder under
`compute/runs`. The seat goes
as its run ends, after its out is kept, and opening the cache clears one a
stopped halo left. A layer records whether it was laid in a seat, and opening a
cache drops a layer laid under the other layout, so a macOS line laid before
seats builds once from nothing. A run whose first line's seat another run holds
waits for that run to end, so each run of a line builds at the path its layer was
built at. A run that writes the line goes before those that only read it, since
every run starts from the layer a writer leaves, and a run stopped while it waits
gives its turn to the next. Only the first line's seat holds a tree, so no run
waits for another line's. A run that finds a seat held there, or at its first line
by a run a restarted halo found again and has not yet taken up or a folder that
could not be cleared, clones the same last successful layer into its own folder, never the seat's work in
progress. It can reuse the layer's portable contents, but paths into the seat are
not remapped or shared. Its changes never replace the layer: only the seat can
leave absolute paths valid for the next writer. When a run passes and writes its line, its folder becomes the
line's layer, and the one before waits for the next writer as above, or goes where
the run did not start from it; the folder of a failed run, or of one
whose `writes` is false, is dropped, and so is one holding what a clone cannot
carry (a socket, FIFO or device, or a file or folder its owner cannot read),
which the run's log says. The run's end is told before any of these folders is removed,
since that takes minutes on a busy disk and nobody waits for it: they go right after,
and a halo that starts again clears what was left. Only a run short of room waits for
them to go, then for the layers kept before the present ones, the least
recently leased line's first, and only then empties lines. A run starts only once
the free space of the cache's filesystem (statvfs) covers what each run now
building, itself included, has still to write: its line's record less what it wrote
so far, which is read from its folders only where the disk doesn't hold all their
records. Where nothing is left to go, it starts with the room there is. Each line's
manifest records the most a passed run of it wrote since one built it from nothing,
that one included: in its copy of the line every file it made or changed after the
copy was laid, by ctime, and its whole tree where that lies on the cache's disk, since a
build may keep its target folder there as well. So a run that starts from a layer
asks for as much as one that builds from nothing. A clone of the layer costs it nothing,
but what changed since may have all of it built anew, and its tree is no smaller for
the layer. What a run wrote is counted in its own folders as it ends, and never by the
disk's free space, which every other run moves too. What it removed before it ended
is therefore not counted, so a step that needs much room leaves its work in `TMPDIR`, which
goes with the run. A failed run records nothing. A run builds in its first line; what
it names beside it, such as a store of fetched sources, asks for no room, however new
that line is. A line without a record counts as the largest on the machine, and a machine with
none empties nothing. A line an earlier halo kept has no record: that halo saw
only how far the disk's free space fell while a first run went, which every other
run moves too. Until such a line builds from nothing once it asks for that fall,
or for its layer's bytes where they are fewer, and for itself alone: it never
counts as the largest, or a few first builds begun together would each ask for
what the whole machine had written and empty every line. Where
runs copy the layer, a lease first makes room for the copy beside what those
builds have still to write. It copies while no other run makes room, and its run
builds from nothing where the layer does not fit. Where the lines keep more than the computer's owner lends the caches (above), the
layers before the present ones go for that, and then lines are emptied by the same order. The
last run to end on the line it built in leaves the disk room to build that line
again, as much as the record says and, where runs copy it, the layer once more,
whether it added a layer or not: on a disk its line filled,
every run of the line fails and none would add one. A run whose line others
still hold empties nothing. One run makes room at a time, so runs
that begin together each read the free space the one before it left. Short of
room, lines empty whole. An emptied line costs its next run one build
from nothing however much it held, so the line that holds the most builds goes
first (its bytes over the most a build from nothing left in the folder of any line,
which each manifest keeps beside the record, whole ones counted): one whose runs
sweep nothing gathers a build of every commit, and emptied last, as the line in
most use, it would push out every other. Among lines that hold one build the
least recently leased goes first, in the lease order each manifest keeps across a
restart, so the line just written goes last and then builds cold. No line a run
holds empties: where runs clone, its run shares the layer's bytes, which
removing the layer would not free, and where they copy, a run that holds the line
may not have copied it yet. The run's log says how many
lines emptied before it began, and ends with what the cache kept of it; how
many emptied after its end the halo's log says. A toolchain's `env` points a tool's cache into it, as
`CARGO_HOME=${CACHE}/cargo` (a run whose toolchain folder holds no `env` says
so in its log, since its tools then keep nothing), and the rust toolchain's `target-used` keeps a run's
cargo target dir to exactly the units its build used, and its git checkouts to those it built from
(`ops/README.md`, Build hosts' tools).

A run's log is written through one pipe: each step's stdout
and stderr in turn, and the host's own lines (why it did not start, what the cache
kept) all go into it, and the host writes each line to the log's file
beginning with the UTC time its first byte arrived, as
`2026-12-06T09:21:07.123Z `. A carriage return ends no line, so a progress
line is stamped once, as it begins. The log is kept once every process that
writes to it has ended; a write the disk refuses still drains the pipe, and
the run's summary then says its log was cut short.

When a run ends the host puts its log and the files of each folder its `keep`
names as blobs and answers the guest that asked `NextFiles` with `KeptFiles`: the
outcome (exit 0 is `passed`, any other exit or a signal `failed`, a run it was
told to stop `cancelled`, one it could not start or wait for `errored`), the
exit code, a summary line, the log's tail, each `Files` folder's files as
chunks by their path in the tree, each saying whether the run left it
executable by its owner, and each `Blobs` folder's files as held blobs of its
kind (`{path, blob, size}`), so code a run builds is held as kind `program`
under its code id with no put of its bytes through a block. A run it was
told to stop keeps nothing, so the host puts none of what it left. A put cut short, by a stop,
a lost node or a refusal after it landed, leaves blobs the run's end does not name: once that end
is told, the host asks its node where the put's frame landed (`/v1/tx/find`) and ends its bundle
with blobs' `Release` over that bundle alone. A halo that stops before it did leaves the bundle.
What a run keeps, and what its kept files mean, is the guest's: compute keeps
`out`, and the packs of the commits a run made, which a step of its own writes
(programs `crates/app/compute`).

A confined run, and every command a program starts in an env (`KeptIn`,
`AskingIn`, `RunIn`, and the older `Start`, `StartWithin`,
`StartKept`, `StartAsking`, `Run`, `RunWithin`), is kept by a keeper of its own: the halo's running program started
as `halo keep` in a session of its own, which holds a folder for the command's
life, writes its output there or into the log it is given, takes a stop through
the folder's FIFO and leaves the command's end there. That word is read before anything
else the process carries, since its file may be named `ducktape`, as it is on a Mac whose app
runs the node, and its env is the command's. An env's command is
confined by its keeper: the keeper itself runs unconfined, as the halo's own
program, and starts the command under its folder's sandbox rules, or, fully
confined, starts the bubblewrap (or Seatbelt `halo confine`) command line the env
built, whose env file and resolv.conf lie in the kept folder. The keeper
stops the command or run by its process group. The halo waits on that end, not on a
child of its own, and on a thread of its own rather than the runtime's, so a run
or command outlives a change of its slot's code and the halo's own restart, and
a halo told to stop lets go of its keepers at once; the node's systemd unit
carries `KillMode=process`, so stopping it stops the halo alone. On its first ask a halo
takes up every command kept in its placement's `kept` folder under the id it was
started with, so `NextIn` and `StopIn` reach it as before and `Held { name }`
finds it by its name. A running command is never cleared; an end no ask
read through a whole halo life, or a folder whose record does not read, is
cleared at the next start. A confined run is found by its name with
`Held { name }`, answered with its `Started` (under a new id) or none, and waited
on as before: on its first confined ask a halo marks every run folder it finds
`unclaimed`, `Held` claims one, and one still unclaimed at the next start, or
whose ask or end does not read, is stopped and cleared. The end of a named command or
of a confined run is let go only once a run that was told it ended well, its
frames landed: until then `Held` finds it and `NextIn` or `NextFiles` answers it again, across a
change of code and a restart, a confined run's end being all its folder still
holds. An end is told as its answer is handed to the program, so one that came
only as the run ended was told to no one. A stop reaches a confined run whatever
it is doing: one stopped while it places its inputs, waits on its node or puts what it left ends `Cancelled`
and keeps nothing. A command that ends is answered whole (`NextIn`, its stdout and stderr
apart), or a background one writes both into its log as they come; it answers
the `pid` its keeper started it as, written in its folder, and is stopped by its
id. Ids count on in a `numbered` file in the placement's folder, shared by its
commands and confined runs, and its logs live under `process-logs/<folder>`, so
no id, `kept` folder or log is given twice across halo lives. What a placement
kept is its own: once its slot leaves this computer its commands are stopped and
cleared, and on each reconcile the halo stops and clears what a folder no slot
places here any more kept (`kept` and `compute/runs`), every such folder on its
first reconcile, when it also removes each folder of `process-logs` that names
no folder of a placement (those of the earlier per-placement-id logs included). A whole `RunIn`, which its program waits for in the
ask itself, is kept so too, and stopped and cleared by the halo that finds it after a restart, since nobody waits for it by then. The halo lets
a confined run go, and stops it, once its slot leaves this computer, asks for grants it doesn't accept or is no longer given
what the run has open. A name
is its own until its end is told: a second `Steps`, `KeptIn` or `AskingIn` under it
before then is refused.

What a command or a run has open stands beside it (`shown` in its folder: whether nothing confines it, and else each
folder opened to it, links followed). As the owner's row changes, the halo stops each one that has something open the row gives no more, or
whose power it gives no more, whichever halo started it, and judges each once more right after it started, since the row may have changed
meanwhile. The rest go on. A command from before, with nothing beside it, goes on while its program has `shell`.
Hearing of a command and stopping it ask for no folder, so a program still ends what it started under a wider row.

A shell command started to take asks (`AskingIn`) is kept the same way and
is given an asks folder, `asks` in its kept folder (a confined command may write
in it, never replace it or anything above it), named to it in `DUCKTAPE_WORKSPACE`, with
`ducktape` and `git-remote-duck` first on its `PATH`. Both are the halo's own
program, which a confined command reads and runs but never writes: on Linux a link
kept in the command's own folder, so a command that outlives its halo's update goes
on with the one it was lent. That `ducktape` is not the command line of
this repository but eight verbs, none of them a word the halo starts its own program with;
it is the one in the folder that env names, called by its bare name or by that path. Any
other file is the command line and the node, whatever its name, so an agent starts a
node from such a command and the node stays one when it becomes a core.
`call <program> <op>`, `query <program> <query>`
and `blob put <kind> <path>` (which first copies its file in, read as the command itself reads it)
are answered by the placed program, and so is each line of the input of `relay`, as an ask `{"line": ...}` of
its own: none waits for the answer to one before it, and each answer but `null` is printed as a line once it
comes, so a program speaks a protocol of lines, such as an agent's to its tools, with what the command starts.
`seal <program> <node> [<for>]` nobody answers: it seals
its stdin to that node right there, as the command line's does, so a value a command made
stands in no ask. `logs`, `left` and `end <pid>` the halo answers itself:
`logs [<how many lines>]` prints the newest lines of its own log, 200 unless told, each with
the time it was written; it is the node's log where the halo runs inside one. No read over HTTP
says as much, since every one at `DUCKTAPE_NODE` that is not of the chain is answered by the
node the halo goes through, often another computer. A halo inside the app keeps no log of its
own: the app's holds the lines of every network it has a halo on, so `logs` is refused there,
saying so. A command of a program without `shell` is refused it as well: who reads a computer's log is its owner's to
say (below), and such a command is held to less than its owner. What a placed program logs stands in neither: that is the program's own log, below.
`left` lists what the env's earlier commands left running, which a command confined to
its folder may not signal, and `end` asks one of those to stop, or
with `--now` stops it at once. A process was left when it carries the env's folder as
its home and the asks folder of a command of that placement that has ended, by the
halo's own record of what it runs; nothing else is listed or signalled, and only Linux
tells a halo that much of a process. An unconfined command is
sent to `ps` and `kill`, which reach them. Each verb but `seal` writes an ask,
wakes the halo through the folder's `asks` FIFO and waits on a FIFO of its own,
so no unix socket is needed where a confined shell may open none. An ask is named
by its place, one after the highest in the folder, so `NextIn` answers the first
asked first, and goes on in that order after a restart. It answers one whole ask
at a time, as `Asked { ask, body }`, reading no link, until the program
answers it with `AnswerIn`: a command's asks take effect in the order it made
them, and one that waits holds those behind it. `NextBeside` is `NextIn` for a program
that answers several at once: it names the asks it holds already and is handed the first
that is not among them. The command's keeper holds
`running` in the folder for as long as the command runs, and an asker waits on it
beside its answer: whatever still waits when the command ends, its own children
left behind included, ends with it and says so. `PutAskedIn` (Shell and Submit) links the copied file in
as a blob the node puts and answers its bundle, blob, framed length and size; the
copy stays until its ask is answered, so an ask heard again can be put again.
An ask unanswered when the halo restarts is heard again, and the folder goes
with its command.

**The log of a placed program.** What a program does on a computer it can say there, a line at a time (`log`, asked
without a grant and answered at once): the halo writes the line as it is asked, so one said before a trap is there, under
`program-logs/<the program's name, @ for each />` in its home, which the halo's user alone opens. Beside them it writes what
it says itself of that program: each run handed something a halo starts seldom (a placement, a cut, what a run left, a
stream), why a run ended refused or trapped, an op that did not land, and code that does not run here. A line is
`<number> <time> <run> <halo or program> <text>`, its control characters written out and cut at 2 KiB, and the log is five
files of 10 MiB, the oldest let go as a new one begins (`crates/node-home/src/program_logs.rs`). No program names a place in
it or reads one, its own neither, so a program needs no grant to log and gains none by it.

Whose log is kept is the computer's owner's to say: the halo keeps one for as long as the halo program holds the row
`log-kept/` with the node and the program, and removes it once that row or the slot is gone. For any other program `log` is
answered and nothing is written. Where a log is kept, the halo's own log says that a run ended refused and leaves out why
(`placed_run_refused`, `placed_run_left_open`), since more people read that one.

Whoever sits at the computer reads one with `ducktape logs <program>` (or `halo logs <program>`), from the files. Anybody else
asks the halo program, which decides by the owner's word who may and then writes a row under `log-asks/` with the node and the
ask's number, an `Open<halo::LogAsk>`. Once the computer is listed under its owner, the halo follows those rows and answers
with that program's op `log_read`: the lines, at most 64 KiB of them and the number to ask on before (`halo::LogLines`), or
why it finds none (`crates/halo-node/src/placed/log_asks.rs`). After a restart, both a reading and a preview wait until the
halo has opened that program's log, knows from the full list that it keeps none, or reports a disk error.

By default the halo trusts its node to tell it what was allowed. It follows the newest height a member told it of, so a
member that is behind brings no ask back. A halo that verifies what its node tells it waits for proof of the ask. When a
row goes, the halo stops answering it. That cannot recall an answer already sent: even a refused op can stand in a block,
where everyone on the network can read the lines.

Where the owner was shown the lines first, the ask holds the SHA-256 of their text (`LogAsk::exactly`), and the halo answers
that very text or an error, never a line logged since. Inside the app it refuses any other account's ask without that digest,
even before the network hears that the computer now runs in the app. A reader allowed outside the app must ask again.

The halo shows the lines to the computer's owner without the chain, on the halo role's own lane, `<the program that fills it>/logs`
(`role::halo::LOGS_LANE`, `crates/halo-node/src/placed/log_lane.rs`). An app opens a stream there as it follows any lane
(`lane.follow`). It signs the ask (`LogShow`) for this lane of this computer. The answer (`LogShown`) is an age file sealed to
a key made for that one ask. A node that only relays the answer cannot open it. The halo asks its own node which account
holds the signing key and shows nothing unless that account owns the computer. If that node falsely names its own key as
the owner's, it can get a preview itself. A halo that requires proof cannot establish whose key asks, so it shows no
preview. The owner can still read the files at the computer.

A halo tells the network that it does all this (`Runs::keeps_logs`) and whether it runs inside the app of the person at that
computer (`Runs::in_app`), which the program that decides may go by.

An approved command (`StartApproved`, `WriteApproved`, `ReadApproved`, `HearApproved`, `AnswerApproved`; grant `command`) is one a computer's
owner approved for one program under a name: a row of the halo program's, `approved/` with the node, the program and the
name, an `abi::role::halo::Approved`. It names the file and the words after it, the folder of its parts
where the command is more than one file, their checksum, the folder it works in and the TCP ports it reaches. Where the
owner also let it reach one place on the computer's own network, a second row under the same key, `approved-places/`, holds
that place, an `Open` of an `abi::role::halo::ApprovedPlace`: one IPv4 address and one TCP port of it. The
program that asks names the approval and nothing else, so it starts nothing its owner did not read.
At each start the halo reads both rows proven at its newest head, follows the links of each path, takes the
checksum again and compares: a row that is not there answers `Unapproved`, and another checksum, or a row that holds none
yet, `Another` with the one found, which is how a first approval and one for an updated file learn what
to name (`crates/halo-node/src/placed/approved.rs`). A file is summed by its bytes; with parts, the sum covers the
file's, each part's path and sum and where each link leads, and a link out of that folder is refused. Where the
way to the file, its parts or the folder it works in goes through a folder other programs' commands may write, the start is refused. The
file and its parts may not lie in the folder the command writes, nor may that folder hold or lie in the
halo's home or the placement's own. The command runs as in a `Full` env with that folder as its home and its one writable place,
reading the system folders, its file and its parts, except that it is given no way to its node:
no port of it, and neither `DUCKTAPE_NODE` nor `DUCKTAPE_NETWORK`. It opens terminals of its own, as an agent does to
run a shell (`sandbox::TERMINALS`), and on macOS listens on the computer's loopback, as an agent does to talk with its
own parts: what else runs on the computer reaches what it serves there, and it reaches there the ports named alone.
It reaches the internet that `http` reaches, over IPv4 on the ports named, and nothing of this computer or its network but
the place its owner named. On
Linux pasta makes the command's network, and before bubblewrap starts there `halo beyond` sets its rules
(`crates/networking/routes/src/closing.rs`), which the command can't take back. The first lets TCP port 53 of the
computer's name servers and the place named through, the next closes every range no public address lies in,
those where a cloud serves its own machines alone and the public addresses the computer holds or is seen at
(`crates/halo-node/src/placed/beyond.rs`), and the last lead out on the ports named alone.
`halo beyond` stays while the command runs, and closes each further address the computer comes to hold or be seen at,
which the halo writes to `further`, a FIFO in the command's folder: to each command in the folders of the slots listed
here, whichever halo started it. A command that can't be told is stopped, and one whose
keeper is gone ends, as nothing holds that FIFO open for it then. The name servers let through stay those of its start, and
the place named stays open though the computer comes to hold its address or be seen there. A
name is resolved over TCP port 53, so an approval whose command names hosts needs that port too. On macOS those ports of
the computer's own servers and of its network stay reachable, as Seatbelt gives no command a network of its own and tells
no address from another, so a halo there refuses to start a command whose owner named one place. A halo from before
`approved-places/` starts it, and it doesn't reach the place.
Its keeper holds a dialogue with it (`crates/halo-node/src/placed/dialogue.rs`): `WriteApproved` writes its input whole, one write
after another, and `ReadApproved` answers what it wrote past a byte its asker names, waited for, then its end with its stderr. It
is given an asks folder too, as `AskingIn` gives one, for what it asks the program: `HearApproved` answers the first ask
its asker doesn't hold yet and `AnswerApproved` answers one, so whatever it does beyond its folder and those ports, the
program does or refuses. The halo answers none of its asks itself: `logs`, `left` and `end` are refused. Its
output is kept in its folder until that end is told, so after a change of code or a halo's restart a run
finds it with `Held` and reads on from any byte. `Stop` ends it, and so does its approval: the halo follows
those rows, and stops a running command, whichever halo started it, once its own is gone or either says anything else than
when it started, or its program no longer holds `command` there. All it started ends with it: on Linux with its process
namespace, and on macOS by the service only its own profile opens, which its keeper finds each process of it by, whatever
session that moved to (`crates/sandbox/src/marked.rs`).

Every `ducktape` command asks the node once: a refused, reset or cut
connection, a cut answer and every error status, a 502 or 503 included, reach
the command as its failure, and nothing asks the node again on a timer. Only a
blob read goes on past a cut answer, from the byte it holds, for as long as each
answer brings more (`/v1/blobs/ranges`, below), and one of a long blob is asked over
several connections at once.

A halo's placed runs ask their node again at its next head when it did not
answer or did not know the block the ask was signed at, so a run whose call a
dropped link cut finishes once the link is back.
What the halo itself reads and puts for such a call is asked again so too: the
files a confined run starts with, the way to the node that such a run and a
fully confined command are told, and the blobs a run or a program leaves. So a
run that starts while the link is down starts once it is back.
A frame it sends again that the node already holds counts as sent. One whose
anchor its node does not know while a block may still hold it was signed past
where that node stands, as just after the halo went through another member. That
node did not take it, so the halo sends it the same one again at each head until
it comes so far. One refused because its anchor aged out counts as sent if the
chain carried it, and is signed again at a newer head if not. A frame the node
took is carried until a block holds it: at each head the halo asks its node where
each frame it carries landed (`/v1/tx/find`), and a halo that carries none asks
nothing. It lets go of
a frame a block holds, and signs again only one whose whole anchor window the
node shows without it. A frame whose window the node no longer shows whole, or
whose node is one from before the route, is never signed again: whether it
applied is unknown, so the halo lets it go (`placed_submit_unknown`), and a call
that waited on it answers that. The halo's own housekeeping (listing its
placements, its head stream) asks once and tries again on the
next head. A mesh round asks once too, and the next round comes when the chain
writes what the round read, a link to a member the halo dials opens or closes,
an address it asked at its start answers, the halo goes through another member,
or that member tells new lanes; after a failed round it also comes on the next
head the halo hears.

`ducktape run` runs a full node's own halo node beside it, keyed by
`halo/identity.key` in its node keys folder: the workspace, or the folder
`--node-keys` names. It mints that key at start only where the keys are the
workspace's own (setup also mints it before the founding names arrive, and names its public
key to the app in `Details`; the procedure receives its public key and the host folders a run
there may read at resume), so a workspace made before halo nodes still
serves; a node whose `--node-keys` folder holds no `halo/identity.key` refuses
to start rather than serve under a key nothing names.

## Use a network

State reads go through the owning program's queries. The node has no general
key/value get or range scan endpoint. Blob upload waiting reads the blobs
program's Bundle query with the uploader's signer and re-asks on change events.

```sh
ducktape status                         # height, tip, root, epoch, identity, the door and what the router said of it, role bindings
ducktape wallet new alice               # a user key, ML-DSA-65 unless --scheme ed25519; its password from DUCKTAPE_PASSWORD or a prompt that asks twice; prints its public key, then the 24 recovery words, once. The first one signs; a later one, new or imported, says which wallet stays active
ducktape wallet import alice --scheme ml_dsa65  # the key its 12 or 24 words are, under the scheme `wallet new` said; the words from a prompt or stdin, never an argument
ducktape schema                         # every program the network runs, and what each is for
ducktape schema identity                # a program's ops and queries, a line each
ducktape schema identity --op create_agent  # one op: its shape, what it returns and an example to edit
ducktape op identity '{"create_agent": {"name": "chief"}}' --land  # send it as JSON; prints the block and what it returned
ducktape encode identity '{"create_agent": {"name": "chief"}}'  # the bytes that op is sent as, in hex; --raw writes them as they are, for `vote role` and `submit`
ducktape op identity - --land < op.json   # the op from stdin, which holds one past the length a shell gives an argument; `encode` and `query` read `-` so too
ducktape ended 5c1d…                    # how an op stands that `op --land` answered `under_way` with this `id`: still under way, or the block it ended in and what it returned
ducktape submit ping request.bin        # sign a frame with the active wallet and pool it; --preconfirm prints its predicted receipt; --land waits for its block's receipt; both do each for the one frame
ducktape decode identity 0a0b...        # an op's bytes, as hex, printed as the JSON `op` takes, read by the program's live schema
ducktape changes ducktape-industries/files  # follow a program's confirmed writes
ducktape query ducktape-industries/files '"head"'  # a signed read-only call, written and answered as JSON
ducktape query ping --raw request.bin   # the same with borsh bytes, from a file or stdin
ducktape link                           # the link this network opens by from anywhere; --invite puts a new invite in it, for one person who is not on the network
ducktape account Ada --access 'duck://tls-65e87242#…'  # the active key an account of this network, by the invite in the link `ducktape link --invite` printed, which it uses up; prints its number. An open network takes one without --access
ducktape invite-computer                # the line to paste on a computer, which adds it as the active account's; --owner <account> for somebody else's, who is asked
ducktape device join                    # the active key onto an account you have: shows a code of 8 letters, waits until you type it on a device of that account and prints the account's number
ducktape device add KQ4M-9XPT           # the device that shows this code, in a terminal or an app, onto the active key's account: says which key asks and signs once you agree; --fingerprint "1A2B 3C4D" agrees to that key alone, without asking
ducktape seal <program> <node> <for>    # a value typed unseen on one line, or piped in byte for byte, sealed to a node for one program there, in hex: what stands in an op in place of the value. It asks no node
ducktape wallet recipient               # the key somebody seals a value to for the active wallet, X25519 in hex, the same each time and restored by the wallet's words
ducktape open <sealed> --to token.txt   # what was sealed to that key, in hex or on stdin, in a new file this user alone reads; --show prints it on a terminal, and a pipe takes its bytes
ducktape wallet consent --account 18    # the active key's consent to a key joining account 18, as AddKey's JSON
ducktape wallet consent --node-key --account 75  # identity.key's consent to joining account 75, as AddKey's JSON
ducktape mcp                            # the Model Context Protocol on stdio for any MCP client: network_schema, network_query, network_call, network_ended, files_read, files_write, signed by the active key, which must act as an agent account
ducktape programs                       # every program and its code blob
ducktape blob get sha256:…              # a blob's framed bytes
ducktape blob put code.wasm --kind program --wait  # put a bundle, print its ids, wait until it is held
ducktape blob read sha256:… out.tar     # a files file object (files stat's node.file) into a local file, its chunks over --streams streams [default: CPU count], each taking the next 2 MiB and each chunk checked against its id
```

A program is named as `ducktape schema` lists it: the ones a network can't do
without go by a bare name (`identity`, `valset`), every other by its owner's too
(`ducktape-industries/files`). What `schema` prints comes from the program's own
code, read from the node, so it is right for the version that runs there; `op`,
`query` and `encode` read the same description. A program updated under you
shows its new shape on the next call.

Whatever a frame carries, anyone may read, so a value for one node or one
person alone goes into an op sealed, and sealing it is the one step no frame
can do. `seal` does it for a program on a node, in the form the halo's
`secrets` grant opens (above), and `open` opens what a program had sealed to
`wallet recipient`. Neither knows any program: an op that takes a sealed value
says in its description which node it is for and what it is bound to, and a
client that is not this one seals the same bytes itself.

Every answer, at the node's own door or on the halo lane, travels in the content
coding its request's `accept-encoding` takes: brotli, or gzip for a reader that
names no brotli (a browser asks a plain-HTTP node for none). One that names
neither reads the answer's own bytes. `server::coding` codes each answer as it
streams, so a length, an offset or a range of `/v1` counts the answer's own bytes,
never the coded ones. These leave as they are whatever the request takes: an answer
too small to shrink, a part of one (`content-range`), one that already names its
coding, a session's (`/v1/session`), and one whose route says `cache-control:
no-transform`, which holds for a proxy on the way too. `/v1/blobs` and `/v1/blob/get`
say so of blobs that the node keeps in about the bytes they are, since its store packs
every body and knows what each came to: an archive, a picture or a film, which coding
would cost the node's time and shrink by a few hundredths
(`noded::server::stays_as_kept`). The routes that always say so are
`/v1/blobs/zstd` and `/v1/blobs/ranges/zstd`, one zstd stream inside already; `/v1/sync` and
`/v1/snapshot`, which a joining node reads in bulk, the first as zstd frames where it asks so
(above); and `/v1/pin`, `/v1/pin/close`, `/v1/sync/hold` and `/v1/blobs/hold`, a few bytes and
then an answer held open.

A query is a call to a program's `query`, which changes nothing. A signed
query is a frame signed under the namespace `ducktape:query`
(`node::Frame::sign_query`), never under `ducktape:frame`, which every op
signs under: `/v1/submit` takes only an op's signature and `/v1/query` only a
query's, so neither runs as the other. `/v1/query` takes a borsh
`noded::wire::Query { layer, ask }`. `/v1/scan` takes the same `Query` whose
payload is a borsh `abi::Scan { lo, hi, reverse, limit }`, signed, anchored
and judged by the read lists as a query of its target is, and answers that
program's raw entries in the range (`Vec<abi::Entry>`), at most `MOST_LISTED`.
`POST /v1/pin` pins the node's head for a reader: it answers a length-framed
borsh `wire::Pinned { pin, head }`, the block its reads see with that block's
height, id and time, and holds that block's state while the reader keeps the
answer open; the pin ends when the reader lets the answer go, when the node
withdraws its views (as it does to stop) or when its disk runs short of what the pin keeps
(see what a node keeps for others, below), which ends the answer, and no age
expires it. `/v1/scan/pinned` takes a borsh `wire::PinnedScan { pin, query }`, a
`/v1/scan` query of the confirmed layer, judges it as `/v1/scan` does, at the
node's newest view its anchor names, and answers it from the pinned state; a
pin's age never bears on its reader's anchor. A pin the node does not hold is
refused `stale`: its reader pins again and reads anew. `POST /v1/pin/close` pins the newest close a later block stamped the
same way: its `head` is that close's block and its pinned scans read that
close's state; it is refused until the node has stamped a close since it
started. Its body is empty, or a borsh `wire::PinClose { floor }`, a height the node
waits for: it answers once its newest close is at the floor or past it, and at once
where the floor is past the node's own tip. A node from before the floor reads no
body and answers its newest close, so the reader looks at the `head` it is told and,
where that is below its floor, pins again at the node's next head. `/v1/prove/pinned` takes a borsh `wire::PinnedProve { pin, prove }`
and answers as `/v1/prove` does, at the close the pin holds even once a newer
one is stamped; a head's pin is refused `invalid_input`, and a pin the node does
not hold `stale`. A halo's placed reads go through
these, all its runs' on one session. `GET /v1/session` upgrades to a WebSocket a
reader asks many routes on. Each binary message it sends is a borsh
`wire::SessionAsk { id, pass, asked }`: `asked` is `Route { route, body }`, one
of the routes `wire::SessionRoute` names (`/v1/pin`, `/v1/pin/close`,
`/v1/scan/pinned`, `/v1/prove/pinned`, `/v1/blobs`, `/v1/submit`, `/v1/tx`,
`/v1/blocks/facts`, `/v1/status`, `/v1/catalog`) with the body that route takes and `pass` the
read pass a request to it would carry, or `Release(id)`. The node hands each
ask to the route it names, so that route's own checks, read lists and caps
judge it as they judge a request, and answers under the ask's `id` as borsh
`wire::SessionTold { id, told }`: `Status(code)` first, then a `Body(bytes)`
for each piece of the route's answer as it comes, then `Ended`, or `Cut(why)`
where the answer broke. Asks are answered as each is ready, in no order between
them. One session has open what one HTTP/2 connection to the node may, 200
streams, each a request of at most a submission's body and 16 KiB beside it: at
200 asks unanswered the node reads no further ask until one of them ends, a pin,
a follow or a lane asked while 200 of them stand together is
refused `capacity`, and a longer message ends the session. The most a message
holds is `wire::SESSION_MESSAGE_BYTES`, at the node and at a halo's own door
alike. A client writes each ask with `wire::SessionAsk::message`, which refuses
one past it `capacity`, as the ask's route would, so it is never sent: that ask
ends alone and the session's others go on. A head an ask pins
stays pinned until the session sends `Release` with
that ask's id or its socket ends, as a pin over HTTP lives while its answer is
held open. A node that serves this names `session` in `/v1/capabilities`, and a
halo runs nothing against a node that does not.

A session also carries every follow a client keeps, so a client that follows many
programs holds one connection and hears one message at a quiet block. `Heads`
is what `/v1/heads` says and `Follow(Follow { program, keys, flushed, writes,
seed })` what `/v1/watch/<program>` with those parameters says (`writes` is `Every`, or `Under(prefixes)`,
which names no prefix where only the standing queries' answers are wanted), each answered
`Status(200)` and then one `Body` for each message, the borsh `Head` or `Pushed` of that
socket; a refusal is the route's status and body, then `Ended`. `Watch { follow,
watch }` hands a `Watch` to the follow asked under the id `follow`, an ask
unanswered until that follow takes it, and `Release(id)` ends a follow as it
ends a pin. A follow says nothing at a block
that moves nothing of its own: the heads are how the session says its node is
alive, so a follow asked before `Heads` is refused `wrong_state`. `Heads` is
asked once and lasts as long as the session: a second is refused `wrong_state`
under its own id, and no `Release` ends the first. Nothing queues for a session:
the node chooses what it says next only once its client has taken the last
message, each follow is owed at most one, with newer blocks and answers joined
into it as a watch socket's are, and the heads only their newest. So a slow
client misses heads and never hears an old one, and a slow follow holds back none
of the others. A follow that ends, its reader no longer admitted say, is told
`Cut(why)` alone. The epoch cut judges the session by the one message being
written: at an epoch's last block a session still being written a message begun
before the previous epoch's last block ends, with every follow on it, so one that
goes on taking messages, however slowly, is never cut. A node that stops ends it
with a going-away close frame. A node that serves this
names `session_follows`; for a node that does not, a client opens each follow and
the heads as sockets of their own. `crates/node-wire/src/follows.rs` is a client's half,
which `node-client` and the app both link: one session for each node, open while
anything reads it. A `Follow` too long for one message is refused there as a node
refuses one, and a standing query too long is answered `Refused` on its follow,
as a node answers one it does not let stand.

`Lane(LaneCall { node, lane, meta, body })` is `/v1/lane/call` (below) for a far end that
goes on writing: the node opens the stream, writes `body` and finishes, answers
`Status(200)`, then a `Body` with what the far end wrote each time the session takes
one, then `Ended` as the far end finishes or `Cut(why)` as the stream breaks. A
refusal is the route's. It stands as a follow does, asked after `Heads`, let go by
`Release(id)` and counted with the pins and the follows, and letting it go or ending
the session closes the stream, which the far end sees. Its reader is judged again at each
block, as a follow's is, and once no longer admitted is told `Cut(why)`, on a lane that says
nothing too: the far end is told no client's key, so only this node can judge it. The node
holds no more of it than the piece being told, so a client that reads slowly slows its own
stream. A node that serves this names `session_lanes`; a session on one that does not ends at
the ask, so a client looks first.

`Ask::Signed(frame)` runs as
`Origin::External` of its signer, while its anchor is one of the last
`host::ANCHOR_WINDOW` blocks, as an op's must be, so a captured query is not
read again later. `Ask::Unsigned { target, payload }` is
answered only while the program in the validators role answers
`validators::Query::QueryPolicy` with `Open` (the founding file's `queries`,
then `ducktape vote queries`), and refused otherwise: a node that cannot learn the
policy answers signed queries alone. An unsigned query runs as
`Origin::External` of the empty key (`abi::Origin::unsigned()`): no signature
verifies under it and no account holds it, so a read that needs a signer's key
or an account refuses it as it refuses a stranger. No code may read the empty
key as a real one.

Who may read what a node answers is judged in one place (`noded`'s `readers.rs`),
by the newest the node knows, so a pinned or older state is read under today's rules,
and an account reads from the answer that says it was made (`--preconfirm`), a block
before the state holds it.
Two things decide. The first is whether the network answers anyone: a policy of
`Signed` or `Open` does, and `Closed` answers its own alone, which is a key that
reads as an account (`carrier::identity::Read::ReadsAs`, an account's own key or a
reader key it added) and a member computer's. A validators program too old to have
the setting closes nothing, and one that fails to answer it closes the network.
The second is the access role's read lists (`access::Query::Readable`), which keep
single programs from some of those the network answers; a network with none lets
every one of them read as above.
A read that names a program by an id it had before a rename is judged, by both, as one of
the program that runs now (`readers::Read::of_what_runs`).

Where the computer that answers is (`/v1/whereabouts`) is told to its network's own alone, by that same meaning of its own,
whatever the policy: it stands on no chain, and on an open network anyone could otherwise ask where somebody's home is.
One other learns it, since two computers that link directly see each other's address: a browser opened by a link of the
network whose key opens something there at that moment ("A page of a network at home, in a browser", above). The answer
it is met with says where the computer is on the internet and on its own network, so the browser of somebody at home finds
it too. The introducer and the node that brought the offer pass that answer on and read it. Once the key opens nothing it
is told nothing, and a network that has a web address, or chose no introducer to be found by, meets nobody so.

Anyone else is told only how to come in, on a closed network too: what a node says of
itself and of its tip (`/v1/status`, `/v1/capabilities`, `/v1/network`,
`/v1/tells/network`, `/v1/access`, `/v1/card`, `/v1/listed`, `/v1/heads`), what the kernel itself needs of a computer that joins
(`carrier::Read::for_anyone`: the members' keys, the lanes, the coordinators, how its own
key stands), the validators the state records for each epoch, where that computer's
trust begins (`prove::scans_validators_alone`), what became of an op it holds the hash of (`/v1/tx/find`, `/v1/tx/end`), and what a
program declares for anyone in its code's `ducktape.anyone` section
(`abi::section::anyone`): its queries by tag, and the rows `/v1/prove` proves by their
whole key, which is how another network meets this one, under a header that from
`Version::Headed` on holds none of a block's frames. The code of a program that
declares something is itself served (`/v1/blobs` and the routes under it that read one) and is the only
code `/v1/programs` names to them, since its interface is how a client asks. An invite
lets its bearer join and read nothing before. A node also brings a browser's offer to another network for whoever asks
(`/v1/meet`), and tells nothing of its own by it. Whoever an introducer led here, over a link it carried or as a browser
it brought, any network tells this much and less: neither whose its computers are (a computer's row, what the programs that
fill the validators, halo and crosspond roles are asked by name) nor a program's whole code, whose custom
sections still say how it is asked. The routes that say how the node stands, hold a connection for long, step
a fork or take an upload are for whoever is linked with it directly (`server::but_over_an_introduced_link`).
A key an account or a member holds is told one thing more there, what the program that fills the identity role answers it, and
the rest once it is linked with directly.

Neither of the two is told where a computer of the network is, which may be somebody's home. The judge
itself answers them `Members` with each key and no address, and `HaloCleared` with every key, so a halo of
any version reads there members with no address of their own, until an account holds its key and it asks over a
link nobody carries, and is told them whole (`readers::Admitted::KeysAlone`). Only two sorts of address are told to anyone, both on purpose: a
coordinator's, by which a computer joins, and one the holder of the network's links gave crosspond for the
linked networks to dial (`Halos`). A test asks what anyone may ask and fails on an answer that holds a member's
address (`query/tests.rs`).

`/v1/submit` takes a frame of any key, since the
programs judge it, and holds one from outside only once it would apply (Client commands). Over a link an introducer
carried it takes only one to the programs that fill the identity and halo roles. An
upload is taken from whoever may read a blob,
judged by the key that signed its put before a byte of it is on the disk. A lane this node would
dial for its caller under its own key (`/v1/lane/call`) it dials for its own alone, and
halo gives blobs to seated members alone (`ducktape/blobs`, capped `Critical`). The
lists of `server::api` hold every route by who it answers, and a test fails on one that
is in none.

A read names its reader with a read pass: a frame signed under the namespace `ducktape:read`
(`node::Frame::sign_read(key, network, anchor)`, anchored like a signed
query and refused once its anchor leaves `host::ANCHOR_WINDOW`), in hex, as
the header `ducktape-read`, a socket's handshake included. A page, which can set
no header on a socket, offers the protocols `ducktape` and `ducktape-read.<hex>`,
and the node takes `ducktape`; a node that reads that names `read_protocol` in
`/v1/capabilities`, and a page opens its socket on any other with no pass. A
pass never goes in a URL, which every proxy on the way logs: no client here puts
one there, and the node still takes the parameter `read` that apps from before
`read_protocol` send on a socket, until none of them is left. A node
that judges reads says `reads` in `/v1/status` capabilities. The node judges
a query, a change stream (`/v1/changes`) or a watch (`/v1/watch`) of a
program by whether its reader may read that program, a socket as it opens and
again before each block it is told, each standing query at every run (one it refused
runs again once a block changes what that judging stands on), and the
program list by the same rules. Under read lists, blocks, frames, activity and the
sync routes are open to a reader every
list admits and to a member, and so are the node's own records (logs, health,
metrics, traffic, storage, proofs); blobs and the catalog, to a key that acts
as an account and to a member. Nobody is kept from the way in, so a new key gets onto an
account under lists as on any other network: anyone learns what became of an op whose hash they
hold, reads the code of any program that declares something for anyone, a listed one's too (a list
guards what a program answers, never its code), and reads the rows a program declares unless its
list keeps them from it. A read with no pass reads as the empty key. `/v1/status` stays open,
so a client learns the network and tip to anchor its pass at, and a node that was away which blocks
are still held ("The blocks a node keeps"). `ducktape run` (join, rejoin) and the CLI sign their pass
with the workspace's node key. In a workspace without one, the CLI signs it with the active wallet's key where
the network answers its own alone, so it asks for that password only there;
git-remote-duck signs a fetch's with this machine's git key there too, and elsewhere with one
made for that command.

A stop at any moment, a power cut included, leaves a workspace that runs or one
that can be founded or joined again. Every file `node_home::Workspace` keeps
there is written whole: beside its place, synced, then renamed over it, its
folder synced (`node-home`'s `whole`), so a reader finds the file as it was or
as it was meant to be; an unpacked pack or web app is synced file by file before
its folder takes its place. One file marks the workspace as founded, joined or
forked, its descriptor `network`, and `Workspace::mark_founded` writes it last,
after the state and the anchor; no other path writes it. State found
without that mark was never founded: a founding, a fork and a join clear it
(`Workspace::clear_unfounded`: the stores, the `protocol` record, the anchor, the
source, the coordinators listed and told, and `known-network`; the keys, `node.toml` and the
runtime stay, and a join keeps the blobs it already holds) before they write their
own. Only a marked
workspace's records are read as its network's.

A node waits for the disk only where a power cut would take what nobody could give back.
Its votes are on the disk before anyone hears them, or it could vote a second time. A block
it certifies is, because its vote to finalize says that it holds it. A block it applies
leaves its writes in the state, with the row its commitments' logs are written again from,
and in those logs; a block that carried a frame leaves its history, receipts and activity
as well, which no one can make again. An epoch's close puts everything on the disk, and the
first block of the next one is there with its certificate before the node applies it,
because the certificate proves who closed the epoch before. The rest is made again and is
written without waiting: certificates, the archive of finalized blocks and how far the
marshal handed them on, the offsets, the tree and the index over each commitment's log, and
the history of a block that carried nothing. Nothing old is deleted before what stands in
its place is on the disk: a vote before the certificate that makes it obsolete, or a log's
section before the index that no longer names it. A block with nothing in it therefore
costs a few waits, and each wait costs more than what is written: a journaling file system
writes its own records with every one. A node that starts again is handed the blocks since
its epoch opened once more, from the archive or from the rounds in hand, applies none it
applied, and keeps what it lost of them.

Each program's commitment is its op log and the tree over it. A block appends to commonware's
journals. In a store that packs, they hold a program's newest ops, 32,768 of them at most and what a
block adds, and each older stretch of 16,384 ops is one file that nothing writes again, a pack
(`crates/kernel/state/src/commitment/pack.rs`): the ops in zstd chunks of 64 KB, without the key
digests that their rows give anyway, the tree's nodes of height 6 and up that they complete, and the
peaks before them. A lower node is hashed again from the ops under it when a proof asks for it. A
joiner reads packs another node made, so no part of one unpacks to more than 256 KB: what is longer,
such as one long op, lies as it is with its sha256 behind it, and what is held of the parts read
last has a bound in number and in bytes. The runtime opens no file twice at once, so all who read a
pack share one open of it, and it is not let go while one of them still has it. Beside the blocks, a
thread writes up to 32 packs of one program at a time. It hashes the ops it writes and compares the
peaks with those of the tree the roots came from, so what a disk changed never becomes a pack: a
stretch that does not read, or for which the disk has no room, leaves that program's log as it is
until the node starts again (`commitment_pack_failed`), and no block waits for it. The writer takes
the packs in and prunes the journals to their end in the turn each block owes, once the block's
answers are out: no block's answer waits for them, and since that costs the same few waits for the
disk however many packs there are, they come many at once and seldom. A store that lets a program go
waits for the pack in hand alone. Where the journal starts is what says which packs count: a crash
leaves the ops in the journal or in whole packs, and an open removes a pack that no journal goes on
from. A store from before packs has all its log waiting, and gets there the same way with no
other step. Pruning a log to its floor drops whole packs, and a file goes once no reader of an
earlier block has it.

A node packs only what the core it would go back to can open, and no protocol version or vote says
when. A core that reads packs names its build in the state store once it has done its work there, and
says whether the build named before it was another such one; each block writes that row again with its
height (`Writer`, `crates/kernel/state/src/storage.rs`). The first core with packs in it therefore
packs nothing, and the next one starts once it has done its work, whether a vote brought it or whoever
owns the computer. Only the core a start would run again names itself: the one `core/node.moves` keeps as
the one that worked, or, where it keeps none, the file the node is started with, as after
`ducktape core use-installed`. While another is tried the computer may still go back to an earlier one, and
the row stays as it is. A core from before packs moves the height and not the
row, so once one ran in between, the next core waits again. A store that was just founded, joined or
made again waits for the next core too, and a build that names no commit neither counts nor starts.

Before its first pack, a store writes its height in a layout that the cores from before packs do not
read, and from then on it packs whichever core runs it. A core from before packs reads the height
before anything else, so it ends there with the store as it was. Voted, it is a core that does not
work, and the computer returns to the one that did. As the file of `ducktape core use-installed` it
ends at every start, until a file that reads packs is started. Without that it would take the shortened
journals for whole logs and leave the chain.

A node opens every ledger an earlier published node founded. One founded before a
founding recorded its protocol version holds no `protocol/start` row and no `protocol`
record beside it, so the first start here makes the record from the ledger's own rows
(`host::protocol::Recovery::from_rows`): the ledger ran version 2 from its first block
with every rule in force and no assigned responder, which is how each release before the
record ran a network it held no switch heights for. Its validators may import that
history later (`ducktape vote protocol import`), and the ledger goes on under version 2
until the import's first height; whatever an import says of the past, the ledger's own
record decides it there. A ledger with no record is refused where its rows show it ran
anything else: a founding that recorded its version, an import of another history, which
only that import's proof vouches for, or a fork an earlier release made, which does not
say what its parent ran and is made again from that parent instead.

A fork is a throwaway copy of a stopped network's state that runs alone. With
the parent's node stopped, `ducktape --workspace <new> fork new --from
<stopped>` makes it: a fluent31 fork of `state/`, the blob store hard-linked
(the segments it still appends to are copied), and `ForkParent::branch`, which names
the state `<parent>-fork-<height>-<nonce>`, writes `$network/parent`, and
installs the fork's own `protocol` record: the parent's verified record with a
fork entry binding the parent's tip, its state root, the fork's name and the
parent's schedule, whose hash is the fork's genesis and its
`$network/protocol/fork` row. A branch under the parent's own name is refused
before anything is copied. Every commitment starts empty. The parent's root is
read in the parent's own `runtime/`, which keeps the logs its commitments' index
rows in `state/` point into, and the fork is made in its own: `noded::fork` runs
one after the other, so a copy to fork from holds both folders. It takes the
parent's `state/` lock first, so a parent whose node runs is refused at once
rather than waited for. The fork runs the
parent's schedule, except that a fork taken below the block where its network's
validators decided an imported history freezes that history as it stood at the
fork's tip, and every block the fork makes runs under it. `ducktape
run` on that workspace sees the parent row and drives the chain itself: no
marshal, membership, mesh peers or halo seats, a block from the pool every
`block_time_ms`, and no `/v1/sync`, `/v1/sync/hold` or `/v1/snapshot`. Only
there it serves `POST /v1/fork/as`, a frame body taken with no proof as any
signer (`ducktape fork as <key> <program> <op>`; a validators vote is one per
validator key), and `POST /v1/fork/advance`, blocks made back to back up to a
height (`ducktape fork advance <height>`). A frame signed for the parent names
another network and is refused, and a consensus node serves neither route. A
fork signs only with the `identity.key` it mints in its own workspace: `fork new`
and `run` refuse a fork given `--node-keys`.
Since it takes any signer's ops, a fork listens on loopback only: `ducktape run`
refuses one whose p2p, http, tls, halo or live socket is bound anywhere else.
Forking opens the source's blob store, so the store of a source that crashed is
recovered in place before it is linked: fork from a cleanly stopped node.

A frame's body ends with `client`, the signer's own word for the software
that signed it (`ducktape-cli/<version>` from the CLI, the app's
`ducktape-app/<version>+<commit> (<os>; <features>)`), or none. It is signed
with the rest of the body and is part of the submission's id, and nothing
checks it. A program reads it with the host op `HostOp::Client`, which answers
the client of the submission whose frame is running (the messages and calls
that frame makes included, and the frame again when it resumes after parking:
the kernel keeps a parked frame's client beside it, under `client/<frame>`) and `None` in a query, a hook, a scheduled run and
the kernel's own runs. It is for showing and for choosing what to show, never
for deciding who may act.

Reads are open; writes are signed frames. Each frame names a recent block, its
anchor, and is valid only while that block is one of the last 256: the CLI
anchors to the tip `status` reports. A block runs a frame at most once. A node
takes a frame that is signed for its network, names a recent block and no
block has carried yet, while it has room for whoever signed it (below), and
holds it in its mempool until a block carries it or
its anchor ages out. Any member's node takes a frame, so one submitted to a
member without a vote lands like one submitted to a validator: it hands each
frame a client gives it to the epoch's validators over the mesh, and nothing one
took is sent again because blocks passed. For each validator the node's pool keeps
which of its clients' frames that validator's link has taken
(`noded` `relay.rs`): a link that comes up takes every frame still held, those
given while there was none among them, as does a validator newly seated, and a
link whose reader made room takes the next. A
validator reads the relayed frames as they come, puts those of each member in a
line of its own, checks as many of a line beside each other as a line of its
turns runs, and takes them in the order they came. The checks yield to a vote as
its other asks do, and a member has room for its next frame once one of its own
is done with, so a crowd of them keeps only its own member waiting. The validator has
room for twice what a member may hold of its own clients' frames (below), and refuses one
only when it has fallen behind that member by more than this. The node hands it that one
again after the next block, since blocks alone make room. A pool holds an operation once,
in the bytes it first came in, and refuses a member that hands it over with another
proof. A client could otherwise give each validator its own proof, and a leader would
take a quorum to have bytes that only it has. A validator that has not yet applied the
block a relayed frame is anchored to keeps the frame until it has. A link carries
frames plain until its validator has read that this node reads stated frames, so for a
computer that just joined until the members' records are read again (above), and nothing
tells what became of a plain frame. That link takes each once, and what is still held goes
again as the link begins to state, or over the next link. A block holds at
most 16 MiB of frames (`node::BLOCK_BYTES`); a frame no block can carry is refused.

A validator that builds a block also has to know which of the frames others handed it a
quorum has by now, and only the node that hands a frame over can see that: its links
tell it who has read the frame and kept it. So once a quorum has a frame, the node
itself counted where it is a validator, it names the frame to every validator that has
it, on a channel for names alone (`docs/mesh-frames.md`). The quorum has read the frame
and said so after one round trip, and the name takes half of another, so a frame that
does not fit in a block's 64 KiB waits about that long.

Where no name can come, a frame counts as held without one: from a member whose build
sends no names, until it is updated; from one whose link ended before it named the
frame; and at a validator whom no other's link tells anything, as at one that is alone,
and at every one in a new network's first epoch, where blocks also go whole
(`docs/mesh-frames.md`).
Where that is wrong, or a node names what no quorum has, a block comes late, as it does
when its leader sends none.

**A crowd of frames from one party makes that party wait and nobody else.** What waits
for a block shares the node by the parties its questions do (`noded::turns`, below), in
the pool, in the block a leader builds and on the way to a validator
(`node::pool`, `node::room`).

- A frame weighs its bytes and the 16 KiB any request does, so a thousand small ones weigh
  what one of 16 MiB does, which is one block's worth. That weighs what a party holds and
  how far its turns are apart. A block itself carries what its 16 MiB take, however many
  frames of however many parties that is.
- A pool takes clients' frames until it holds two blocks' worth: what runs, and what waits
  to. Holding more would land nothing sooner. While some of that is free any party may use
  it. Once none is, one that holds its even share is refused its next frame with `429` and
  the reason, and one that holds less is still taken, its first frame whatever its size.
  Nothing taken is let go of to make room, so a frame answered as pooled stays pooled. A
  frame relayed ahead of the block it is anchored at takes room like any other.
- What a member hands over has a room of its own at each validator, which the parties share
  as they do that member's pool. Suppose one account fills the pool of every node. What each
  of them took still has a place at every validator, so a quorum gets all of it and blocks
  stay full. A validator with less room would have to choose, each would choose by its own
  timing, and no quorum might hold the same frame. The room is twice a pool's, because a
  member takes new frames as soon as it has applied a block, and the validator may still
  have to apply that one.
- What members handed over counts in the room for clients' frames too, so that account is
  refused with `429` at every node once the others' frames have come. Until then a validator
  may hold a whole pool's worth for each member: 512 MB for 16 members, 3.2 GB for 100. The
  validators' vote says how many members there may be (`member_cap`).
- As long as all that waits is one block's worth, it goes in the order it came, so nobody
  waits for anybody and a frame that needs another party's before it finds it. Past that the
  parties take turns by what their frames weigh: one with little waiting goes beside the
  first of a crowd's, not behind its last. The frames a party gave at one node always
  keep the order they came in there, so one that cannot go yet holds back those behind it.
  Those it gave at different nodes never had an order between them, and hold back none of each
  other's. The parties take turns, too, after a block that had no fuel left to begin all it
  carried.
- Blocks are agreed on ahead of what the node has run. A party whose frames fill the ones that
  wait to be run gets into the next only within its even share of one more block's worth, so
  what a crowd has under way never stands between a newcomer and a block.
- Each leader orders what it builds, and no other validator checks how. Validators whose
  pools hold different frames build different blocks, each fair to what its own holds.

Large bytes travel as blobs, never in a frame. `ducktape blob put FILE…
--kind K` frames each file as a blob of kind `K` and uploads the files to the
node together with a `Put` frame, signed by the active wallet key's account,
that names each blob by id, length and kind. The node keeps the bytes only
when that key may read a blob here and the frame is a valid put naming exactly
those blobs, then submits it.
Whatever sizes the line brings, the node gathers an upload to a piece of a MiB
(`blob::PIECE_BYTES`) before one turn of a blocking thread writes and hashes it, and
the client reads its file by the same piece. On a busy machine such a turn waits
milliseconds for a processor, so one for every few KiB would hold an upload far
below what its line and disk carry. What a member gives over halo goes to the disk
by the same piece, and so does a snapshot, read and written.
Over HTTP/1 a node, and a halo whose commands ask through it, keep a connection only when the
request was read to its end as its answer began (`connections::http::carried`). Any answer given
before that (a read under a pass that is too old, a refused put, a part the node already holds)
says `Connection: close`, so the asker's next request opens a new one instead of going into one
that ends. What of the request still comes is read and dropped, up to the largest thing one may
ask, so the asker that is still sending gets its answer before the connection ends.
The program in the blobs role records the put as a numbered bundle. Every
member gathers every bundle over halo. A validator gathering a bundle not yet
held asks the member that relayed the put first, the one node that holds it
then; everything else, a resident's gathering and a block's read, asks the
validators first, then that member, then the residents. The node that took the
uploads copies the blobs a block's bundles name into its store on one thread,
however many they are, and syncs them a segment (16 MiB) at a time, so a large
bundle takes no more threads from the blocks than a small one. A validator that holds
every blob of a bundle, each checked against its id and declared kind, signs
a receipt with its node key as the last of them lands, without waiting for the
next block, and says it again at each block until one has it. Once two thirds of
the current validators have receipted a bundle, the blobs program marks it held,
and stops listing who receipted. Each node keeps, as rows of its blob store (`blobs/bundles`), the
bundles it has not settled (it lacks one of their blobs, or owes or awaits
their receipt) and how far it has looked through the bundles the blobs program
numbered, so a start reads those bundles alone. In the turn each block owes, and
whenever no block or command waits, the node's writer looks at the next bundle
past that point, one a turn, until it reaches the blobs program's next number:
from the first bundle on a first start, and again after each block. `--wait` follows the blobs program's confirmed writes until then.
Consensus never waits on a blob: a program reads a blob that a program put
or a held bundle names (`ctx.blob_get`), and a node that lacks one when a
block reads it fetches it over halo while the block waits at that read, then goes on
from there: the same receipts, fuel, reads and root as on a node that had it. A `$reads`
read that a validator runs waits at such a blob the same way. When a round
over every member brings nothing, the node asks its source for it on `/v1/blobs`:
any member it holds a halo link to now, over the `ducktape/halo` lane, or, while
it holds no link, the address it joined at, if it joined at one (the workspace's
`source`; a node that joined by an access text keeps a member's key there). It keeps
the blob only if its bytes hash to its id, and logs `blob_from_source` as an error
once for that blob, since the blobs lane is not reaching the members. Until one of
them gives it, the fetch rests, and asks again once what it missed on changes: the
members, a member's link or lanes, this node's own store, an upload of the blob, or
the source. Where the source, or a member that still holds its link, failed to answer,
nothing of theirs need ever change, so the fetch also asks again as the node sees its
network go on: at each block it finalizes or is asked to vote on, and, while it
waits for its core, at each its source passes. A member that says nothing there binds the
blobs lane, as a halo that runs no node does, has answered: it is asked again once its link
or lanes change. A validator holds every blob, so one that says so is still starting and
counts as one that failed to answer. A member that could
not be asked, or whose answer was cut before its
first byte, is not one that lacks the blob. When a
pass has asked the members (whether or not each answered), and the source
answers that it does not serve it, the blob was released after the block that reads it: the
node waits until a source has applied that block (it holds the head of every member it
is linked to on `/v1/sync/hold`, or of the address it joined at while it is linked to
none, and reads the line each sends for a block it applies, so it asks an idle one once,
again where its link ended meanwhile, and goes on at the first to pass; one that took no ask, as
a member that is rejoining, holds none and is asked again once its link ended and came back; when every
linked member refuses, the wait fails and starts over), re-adopts the
state at that head through the join's own sync (each program's op log
resumes from what the node holds, so only what changed is fetched, and in the
files it already has open, since a reader of an earlier view may still hold
them and no file opens twice), logs
`state_readopted` with the height, the reason (`blob_unheld`) and the block and blob it lacked
(`state_readopting` with the same as it lets go of the state it had, from when it answers nothing until
then), and goes on at that head: its marshal hands on that block next and none of those before it, as it does
after a restart. So that a follower behind
its source applies such blocks instead, a node holds at its source
the blobs released past its own tip: `POST /v1/blobs/hold` takes a
frame the node signs with its node key, naming the height it has applied and
anchored to a recent block of the source. The source admits it only for a
member of the network (a validator or a resident halo seats) or a node the halo
role places a slot on (its `Slots` read at the hold's anchor), refuses a stale
anchor, and answers with its own height as it moves until that anchor leaves
the window a submission's anchor has, or the request closes. The hold keeps
until that block whether or not its request is still open, and nothing past
it. The answer's `ducktape-hold-reaches` header says from which height on the
source still has every blob the blocks released: the one named, or a later one where it
had let some go. It speaks only of what its own process saw, so it names no height below
the state it opened on: an earlier process may have deleted what blocks before that
released, or the node that gave the state never sent it. The node renews
the hold at its tip once half that window has passed and logs
`blobs_retained` when its first hold opens, or `blobs_retained_from_later`. A hold
it lost it asks for again as the network finalizes a block or a member's link moves, so a
node that stands still over a blob, re-adopts a state or is too far behind to hear of
new blocks gets its hold back too. A join holds too (`noded::retain::joining`), once it has
its seat and before it reads the head it starts from, and so
does a node that takes its state anew before it runs: the blocks after that state read
blobs the source releases while the node still takes it. It has no height to name yet,
so it names 0, every blob the source still has, reads the source's head only once the
source has answered, and asks for a hold it lost with each later head. It logs
`join_blobs_retained`, or `join_blobs_unretained` where the source refuses or does not
answer, and goes on either way.
While a hold is open, the source keeps the bytes of each blob a block above the
hold's height releases and still answers them on `/v1/blobs`, though no
program holds them.

**A block never deletes a blob.** It marks what it released, as a row, and the
node deletes the bytes by itself, outside consensus and outside the writer
(orthory, engineering 15541, 19977 and 20030). The blob store's own thread
(`blob::Tidier`, which also compacts the store) does it: each block wakes it, and
it takes a page of marked blobs after another, whatever blocks do meanwhile,
until none is left that no hold keeps. `Blobs` gives no other crate a way to
delete. The mark says only that a blob was let go of once; which blobs are still
named is the committed state's to say, and the sweep asks the state of the last
block before it deletes. Its thread ends with the host and lets that state go as
it does: a reader can keep the store open longer, and a state still open refuses
the host's next open. Three things keep the two apart (`blob::Retention`):

- A block tells the store the blobs it names before it writes their bytes
  (`naming`). From then the sweep takes none of them until it reads the state
  that block committed. The sweep deletes the page it took one blob after another:
  the block takes back those it has not come to, waits at most for the one in its
  hand, and writes that one anew. The bytes a
  blobs put brings do not come in the block: they were uploaded before it, and
  the upload stays on disk until the last block that could land its put has
  passed, even while the store holds the same blob, since the store may let go
  of it before the put lands. A restart keeps it too, since its sender was told the
  node has it and sends it to no one again: a start reads each upload an earlier
  process left (`blobs/.staging`) beside the blocks, stages again those whose bytes
  are the blob their name says, and removes the others, cut short as the node stopped.
- The sweep reads no mark newer than the state it asks, and drops only the mark
  it read. A blob marked again once the sweep has come to it keeps that mark, at the
  same height too, so one that lands as the sweep passes goes with the next sweep.
  Whoever marks what landed asks whether a mark will still take it (`will_take`): one
  the sweep has come to takes nothing more, though its row stands until the page ends.
- A hold takes back what the sweep has not come to, and returns once the blob in
  the sweep's hand is none it keeps. So neither a block, a hold nor a re-adoption
  waits for a page of deletions. The sweep reads the marks beside all three and then
  leaves out what one of them marked again, named or holds meanwhile: the first read
  after a start passes every deleted row the store still has, and a block that waited
  for it held the chain up.

Every blob that lands and every one that goes writes rows of the blob index, and each
such write syncs the disk. All that wait when one ends go together in the next, so
however many blobs a fetch lands at once, whoever writes the index waits for the write
under way and its own.

**What a node keeps for others never outweighs the room its disk has left.** Any
account can list a node of its own with the halo role and place a program on it, a
hold lasts for as long as its holder renews it, and a pin for as long as its answer is
left open. So no rule about one holder bounds what all of them keep. The node's own
disk does: how much the file system still lets it write (`disk::space`), a fact no
holder chooses. Two owners go by it, each for what it keeps:

- **Released blobs** (`blob::Retention`). The sweep writes beside each mark what its
  blob takes on the disk, and adds up those that only a hold still keeps. While they
  outweigh the room left, it deletes the longest released first, whoever holds them,
  the node's own snapshots too. So one that stands at height 0 for ever costs a
  follower near the tip nothing. A hold that reached its height and no longer does
  ends its answer, so its holder asks again and is told how far back it goes now.
  Then a follower that reads a blob its source let go of re-adopts the state, and a
  halo's run that does ends and is run again, both as above. What goes is released: a
  source never lets go of a blob its head names. So a follower that no source holds
  anything for stands, after each re-adoption, at the head its source had as that one's last
  pass began, and the next one fetches only what changed since, until it follows.
- **Replaced state** (`noded::loans`). An answer read from the state of one block keeps
  it: what later blocks replace of it, and the blobs they release, stay on the disk until
  the request ends. So a pin does, a join's hold, a snapshot download, the seed of a watch, an answer
  of blobs up to its last one, while the node asks others for one it lacks too, or
  any answer whose reader stopped taking it. At each block the node measures its disk, and ends every
  request since whose beginning the disk has lost more room than it has left, counted
  from the most it had in that time. An answer under way breaks off, one not begun is
  `503`, and what it read goes with it. The reader asks again and reads the state
  there is then. A request that waits for something else keeps no state meanwhile: an upload
  while its bytes come in, `/v1/access?after=` and `/v1/listed` until there is something
  newer to say, `/v1/lane/call` until the far end answers, and whatever waits for the
  release channel. What a request is handed (`noded::ctx::Ctx`) holds none, and its handler
  takes the newest where it reads. `/v1/health` names what is kept, and which requests
  are under way.

Nothing here ends on a clock. Where something else fills the disk, the node
keeps less for others, and where the system does not say how much room there is, it
keeps what they hold.

**Nobody waits behind a stranger's questions.** A key costs its maker nothing, so no count
of keys, connections or asks says whom a node should serve. What a request has the node work
out runs in turns (`noded::turns`), in the line of whoever asks. Each account has a line of
its own, by the key that signed the ask or its read pass, whether it acts as the account or
only reads for it (`readers::whom_it_reads_as`), and so has each halo this node keeps a link
to: a member's, a linked network's, a coordinator. A halo's line is found by its own key
first, since an account names a key as its reader without asking whoever holds it. Whoever
has neither, or signs nothing, shares one line with all the others like it. A line works on
as many asks at once as the node has CPUs to answer with (`--asks-at-once`), and the rest of
it waits, the first to come first.

- There is room for as many bytes to wait as that many of the largest requests take. An ask
  counts for what it carries: one that states no length, as through a proxy that drops it, is
  read before it is weighed. While some room is left, any line may use it. Once there is
  none, a line that holds its even share already is refused its next ask at once, with `429`
  and the reason, and one that holds less is still taken, its first ask whatever its size.
  So a flood of new keys makes strangers wait for each other, a newcomer without an account
  is served as strangers leave room, and accounts that flood get an even share each,
  whichever asks the most.
- Telling who asks costs no one their turn. A key this node looked up before, and a halo
  it keeps a link to, is known by the key the ask claims, and its signature is checked
  at once. Whose line that is, is asked again for every turn: once identity's state
  moves, the key's account is looked up again in the line it had, so a key its account
  let go leaves that line with its next turn, and one that was just given an account
  joins that account's, a watch open all the while included. Any other signature is
  checked and looked up in a line of its own, for keys not met yet, and so is each one
  of a scheme far slower to check than to send (SLH-DSA), or claiming such a key would
  cost the node much and the sender little. A node that starts has met none, so a flood
  can hold up an account's first ask to it, and no later one.
- A turn is held for work alone, never while an ask waits for something else: a block it is
  anchored at, a blob another node holds, a reader that takes its answer slowly. An answer
  of blobs takes a turn for each, and one it finds no room for ends the answer: no record
  ever says a blob is missing that this node had no room to read. Each standing query of a
  watch runs in its signer's turns, and a watch that brings one this node has no room to
  check ends, to be opened again. A frame waits for the pool in a queue of its line apart
  from its reads, as many at once, so one the pool is slow to take holds up none of them.
  What the pool has taken is shared by the same lines (above), a relayed frame by the line of
  whoever signed it, and what the node says itself by its own.
- A device a coordinator introduces, or one with no seat that links in, is looked up in the turns
  of the account that vouches for it, else in its own. Where there is no room it is neither told
  this node's address nor dialed, just as one nobody vouches for is not, and is asked about again
  when it next links to a coordinator or to this node. A live client's
  handshake is checked and looked up in its key's turns as well, and so is each word a halo
  link says of the live tracks and each session it carries here for a linked network's user.
  Those wait however little room there is: whoever said one says nothing more until it is
  judged, and it leaves the line with its connection.
- What a block has the node look up again for what is open already (whose key a live session
  is, whether its grants stand) is the node's own work and waits for no turn, so a node with
  no room takes nothing from a person that the chain did not.
- What a node answers from memory (its status, its tip) takes no turn, and neither does
  what it asks of others for a request: `/v1/lane/call`, and what the release channel
  publishes, the newest catalog and the core it offers. However many ask for that meanwhile,
  they wait for one read of the channel and one download of the pack it names, which any of
  them carries on and which ends with the last of them.

**Connections hold no more than the computer has left.** Anyone may open connections to a
node, stop halfway through what they send, or never take what they asked for, and the node
holds it all meanwhile. So the crate `connections` counts it, for the connection it is held
for, whichever door that came through: HTTP and its websockets, halo's links with the streams
on them, by either of its sockets, the live door, the mesh's own port and its TLS door. It
counts what a connection sent that nobody took yet, a body as it comes in, the piece an upload
gathers, an answer until it is taken, the buffers of a websocket, the changes a watch has not
read, and `REQUEST_HEAD_BYTES` for one that says nothing at all. It counts its files too: its socket, and the one each upload on it is staged in. A put
sent in parts keeps no file open between them.

- Connections and everything else on the computer get as much memory each: what connections
  hold and what is free then are halved between them, and there is always room for one of the
  largest requests. The node asks for what is free on the computer and below each limit of the
  cgroups it runs in, whoever else holds memory there, and goes by the least (`crates/memory`). The
  files the process may open are halved the same way, since a node that cannot open one stops.
  It asks again each time connections took in as much as that request, and at each block, since
  what the node itself holds and opens grows with them. Nothing sets either, and a computer
  that does not say bounds nothing.
- Past that, whoever holds the most loses the one connection of theirs that sent or took
  something longest ago: it is closed, and what was asked on it is dropped. An account counts
  for itself, and so does each halo this node keeps a link to: a member's, a linked network's,
  a coordinator, each from the moment this node dials it. All who have proved nothing count
  together. So a flood of strangers costs strangers their stalled connections, a newcomer is
  let in all the same, an account that holds less than they do is served through it, and nobody
  is let go for being slow while there is room.
- Whose a connection is, the first proof made on it says that nobody else could have brought: a
  read pass, a signed query, a live handshake, a halo link's own key where this node keeps a
  link to it. A signed frame says nothing of it, since a frame in a block is anyone's to send
  again.
- A mesh connection is a stranger's like any other until the mesh writes to it past its one
  answer to a greeting. It does so only to a member that signed for that very handshake. From
  then on the connection is the node's own work: no flood can close it, and it counts among
  what the node itself holds.
- What waits unread in a QUIC connection nobody can see, so a halo link or a live client that
  has proved nothing has the windows of one stream (`halo::quic::UNPROVED`) and counts as
  though they were full. They widen the moment it proves whose it is. One stream is as fast
  either way.
- A run of a placed program counts too, from its first `http`, `http.open`, `http.while` or `lane` on, as a
  connection of that program's: its own memory, what its open streams may hold unread, an answer read whole for it as
  that comes in, and what it sends for as long as that is on its way. A server outside, or whoever came by a lane, its
  HTTP door included, may send without end, or much and then nothing, or take nothing of what it is sent. Where a
  program's runs hold the most, the one whose last such ask, or last chunk from a server, is longest ago is ended
  with every request and stream it has open. Its work is handed out again as that of any run that ended refused,
  but for one that began with what came by a lane: whoever came sees the stream end, and comes again
  (`crates/halo-node/src/placed/outside.rs`). A run that asks neither a server nor a lane is never ended for this.
- A halo that runs on its own holds its connections and its runs to its own computer the same way.

An asker that is refused decides when to ask again. No client here does so on its own at
once: a halo does at the next head it hears of, a node that joins a block time later, and
the app says the read failed.

The same holds for every file a block lets go of: a segment the store has
compacted away goes on the store's thread once a flush, a block's or its own,
has written the rows that stop naming it, and an upload no block can land any
more goes on a task of the blob service.

Lookups share the store's log and read its index with the rows unlocked, so a
block, a query and a serving peer that read blobs at once never wait for each
other's disk reads. What changes the log takes it alone, and once it asks, the
lookups that come after it wait behind it, so readers cannot keep a block from
committing.

The store's thread holds no lock a block takes while it writes to the disk. It
takes the log a row at a time, and a block that asks for it meanwhile has the
next turn. The index is written with its rows unlocked, by one thread at a time
and in the order the rows were staged. A block writes no batch of the store's
thread: when one is ahead of its own it leaves its rows to that thread and goes
on, and they are in the segments it synced until then. The store's thread leaves
its rows to nobody. It waits until they are stored, and only then drops the
marks it read, so a stop in between makes it read them again. A block waits for
that thread in two more places, for one write at most in each: when the records
it puts open a new segment, whose rows go before any others, and when it marks
what it released, since the store of the marks syncs one write at a time. The
segment blocks append to is compacted once it is full, not before. A flush syncs
every segment written since it was last synced, also one another thread is
syncing at that moment, so a block commits no state whose blobs are on no disk.

Nothing on chain changes: the roster, what a program reads and
the roots are as they were. The source keeps the holds it admitted and the
marks as rows of one store (`blobs/retention`), so both survive a
restart alike: a restart drops nothing a hold still keeps. The rows of both stores are deleted by the million, and a
deleted row costs a walk as much as a live one until the store compacts it away,
so deleting a blob walks no rows of the blob index and no mark that went before it. The node's own readers
hold in memory: each snapshot it reads
at (the view a query, a blob read or a watch reads) holds the blobs released
above its height until its last reader lets it go, within the same bound, so a read that began
before a release still finds their bytes, and the sweep deletes them once
that reader is gone. A halo holds at its node through the same hold client
(`node_client::Holder`), since it asks for rows and then for the blobs they
name in separate requests: from the lowest height a placed run or query still
reads at, taken again as soon as the node ends it. It ends every
`/v1/changes`, `/v1/heads` and `/v1/watch` socket then, and every `/v1/session`
that hears the heads, with all its pins and follows, since the blocks it
skipped are told to none of them. So a follower asks again and reads at the new
head (a heads socket, and a session's heads, open on it, as the source names it),
and the live relay re-reads every grant and key it admitted. A
stop asked while it waits or re-adopts is answered at once. A stop while it re-adopts
leaves a state with no height: when the node starts again, it joins again
by itself, writes the anchor it joined at, and logs
`state_rejoined` with reason `state_unmarked`. A state has two halves, the
database in `state/` and each program's commitment in the runtime's storage, and
they are thrown away together (`state::discard`), the database first, because
either one left behind would be read as the state's again. The database packs each
block of a table it writes with LZ4 and says so in that block, so a table an older
build wrote plain reads beside them, is packed when the database next rewrites it, and
a build that writes plain tables reads both. A state the disk
damaged in either half (`state::damage`) is joined over the same way, with reason
`state_corrupt`: a block, journal entry or page whose checksum no longer matches
what was written, a file that is gone or cut short, a read the disk refuses, or halves that end at different blocks
by more than the last one, which the store writes again by itself. A database that
lost its newest rows opens some blocks back, before the block the commitments are at.
Where the node's own finalized blocks lead on from there it goes on by itself: it cuts
the commitments back to the database's block (`state_taken_back`), checks the root
against the one those blocks carry, and applies them once more, as it applies any
finalized block. Each commitment's root from before the cut is kept in the database
until the state is past it: a block that ends at another root there is damage, so a
node alone in its network never takes a wrong state for its own. Where the blocks do
not lead on (`state_not_taken_back`), it is damage like the rest. A read that
gave nothing back may also be the node stopping, so the node then reads every
file of the state through before it calls it damaged. An index row that does not
read damages nothing: a proof reads the log in its place, and a node whose block
needs that row starts again and builds that program's index from its log. Joined
over as well
is a state whose root, at the last block of an
epoch, is not the root the next epoch's first finalized block carries for it
(`apply_failed` names the two roots): a node that meets one
while it applies a block logs `state_corrupt`, removes both halves and stops
with an error, so its supervisor starts it again and it joins again;
one met as the node opens its state is joined over at once.
A state whose root is another because the network runs a program this computer cannot
compile is not damaged, and one taken anew would come to the same. That node keeps
its state and stops, and names the program and its code (`Error::Unmade`).

What a failed read says of the disk is told in one place (`crates/disk`), and each
store asks it of its own errors alone, so a bad sector under one store never throws
another away. Damage is a checksum that fails, a file that is gone or cut short, or a
read the disk refuses. Data that reads whole and does not decode is not damage: a
release that reads an older one's files wrongly would find that on every node at once,
so the node stops and says so instead. Beside the state a node keeps:

- `history/`, `activity/` and the blob store's own databases. One that fails its checks
  is marked (`table_damaged`) and the next open begins it empty; a damage met while the
  node runs ends it with an error, so its supervisor starts it again.
- The marshal's finalized blocks, in the runtime's storage. Where another validator is
  seated, a finalized block is surely held elsewhere: damaged stores are thrown away
  together (`marshal_discarded`) and the marshal asks the members for the blocks from the
  node's anchor on, which moves to the first block of each epoch the node reaches. A
  file beside them, `<network>-marshal.mark`, says whether a run is using them and what it
  met; after a run that was cut off, the blocks of the rounds in hand are read through.
  The marshal goes on from the newest block that the state, `history/` and `activity/` all
  hold, or from before it, wherever it had got to itself (`marshal_set_back`), so each is
  handed the newest blocks it lost again. The node's own finalized blocks are those of the
  rounds in hand too, which hold the ones the archive has yet to put on the disk. The node
  takes its seat only once it is past the newest finalized block it holds and the oldest epoch
  whose votes it still keeps (`state_caught_up`), because under an earlier state it could vote
  a second time.
- What nobody else can give stays as it is, and the node stops with the reason: the
  votes of the running epoch (a node that forgot them could sign two blocks at one
  height), the `anchor` that says which epoch it was last in, the node's keys and
  descriptor, and the marshal's stores of a network's only validator. So a network's
  only node goes on after losing the newest blocks of its state or of these stores, and
  stops where it lost the same blocks of both.

`history/` takes a block applied once more as it did the first time, and `activity/`
passes over the ones it holds. An activity index that lost a block that carried a frame is
filled by nothing, since only running the frame says who acted in it: it says that it holds
history from the next block on (`activity_gap`), as one does on a node that re-adopted a state
past the blocks it had indexed. A joined node seeds its own from the activity program's rows in the state
it joined at, a page of them at a time, and says it is seeded only once it holds them
all (`activity_seeded`), so a seeding cut short, as a node that stops cuts it at its next
page, is taken again from the start.

No node depends on the one it joined at, and the founder is no exception. Beside
its state, in `known-network`, each node keeps what it last read of its network
there: the members with their halo addresses, the lanes and the validators it
believes, written whole whenever one of them changes. The coordinators the network
listed last are in `coordinators` beside it. A node whose
state does not open starts a halo on those two records (`state_rejoining`), waits for a
member to link, and joins through it; one that does not give a state the node can
take (`member_unjoined`) hands over to the next, each asked once. A member that stops
answering while the node syncs from it hands over too, and the sync goes on from what
the node holds, for as long as it takes. A node that joined by an access text links to
the member that text named as well; where `known-network` does not read, that member is
the only one it knows, and the halo takes the lanes it opens from the table the member
tells. That halo then
leaves its socket to the one the node runs on. A node that knows no
other member and joined at no address keeps the store and stops. Every join over a directory removes the state store it
finds there before it adopts, keeping the blobs, so a damaged or half-written
store never ends a join and is never read. A program an earlier join finished is
gone on with, and synced once more from nothing when it does not read; one it did
not finish is synced from nothing. A re-adoption that ends writes its anchor too, so a plain
restart starts marshal from the adopted head, which marshal's own archive
may not reach. A read of
such a blob (`/v1/blob/get`, `/v1/blobs`) asks every member once, or none
when the node already asks in the background: if none gives it, `/v1/blob/get` refuses it as not found and `/v1/blobs` answers its
record as below and goes on to the next id, while the node keeps asking in the
background, one fetch per blob however many read it. Each record of a `/v1/blobs` answer
(and of `/v1/blobs/zstd`, the same answer as one zstd stream) is `0` for a blob it does not
serve or `1`, a little-endian u32 length and the framed blob. A request that carries the
`ducktape-blob-outcomes` header (`node_client::wire::OUTCOMES_HEADER`) reads each record as a
borsh `node_client::wire::Served` instead: `0` only for a blob nothing names, `1` as before,
or `2` and a `Refusal` for a blob this node does not hold yet or could not read. core's
node-client and git-remote-duck send it; a reader without it keeps the two-record form. The
node never ends an answer early to say a blob failed. It reads the blobs an answer asks for one
after another, many small ones in one turn of the asker's (`run_of` in `crates/noded/src/server.rs`).

git-remote-duck reads every object through `/v1/blobs/zstd`, because a clone goes no faster than one
thread of the node packs its answer. The brotli that `server::coding` gives a page took 3.4 times as long over
2,000 of core's files (8.4 s for 14.8 MB, against 2.5 s for 9.0 MB as one zstd stream), and a proxy
asks the node for gzip and brotli alone, whatever the reader takes, so the zstd is the answer and not
its coding. The order it asks in matters as much: Forge keeps each version of a file whole, and a
stream compresses it against what came shortly before. `Trees::listed_by_path` lists the versions of
one file together, which makes all of core's files 194 MB, where the order of its commits makes them
495 MB. A commit or a tree the listing read goes into the pack as it was read, and is not asked for
again.

A fetch with a depth (`git fetch --depth 1`) ends at commits cut from their parents, so there is no parent's
tree to compare theirs with. It is compared with the tree of the newest commit that git says it holds and
forge holds too, and what differs is sent. Only a reader that holds nothing of the repository is sent such a
commit's whole tree: 47 MB for the app's and 30 MB for programs' in December 2026, two to three seconds of a
processor each.

A fetch with `--filter=blob:none` is sent every commit and tree and only the files' contents git names by id,
which it does as it checks files out. git marks a clone partial whether or not the filter was served, and from
then on asks each object it misses by its id alone, naming nothing it holds: unserved, each of those brought a
whole history. `tree:0` is answered like `blob:none`, and any other filter with everything.

`POST /v1/blobs/ranges` takes a borsh list of `(BlobId, offset, length)` in
blob-body bytes, not framed bytes. It applies the same readable/retained and
fetching rules as whole-blob reads. The response is a little-endian u32 count,
then each item is `0` when the node does not serve it or `1` followed by exactly the requested
number of body bytes. With the `ducktape-blob-outcomes` header, `0` is only a blob nothing
names, and `2` and a `Refusal` is one the node does not hold yet, could not read, or whose
range is out of its body or overflows (`invalid_input`);
zero bytes at the end of a body is a valid range. Disk reads run off the RPC
executor, and a request decodes a blob, or a frame of a framed one, once for the
ranges that follow each other inside it, holding only that piece.

`POST /v1/blobs/ranges/zstd` takes the same list and answers the same bytes as one zstd stream, which is
how an app reads the code of a network's views. The brotli that `server::coding` gives a page took 12 s of
a processor over the 27 views of one network in December 2026 (145 MB, sent as 47.5 MB), so no line carried
code faster than about 4 MB a second; this took 0.6 s and sent 34.4 MB. Views are built from the same
crates and repeat one another megabytes apart, so it looks for a repeat as far back as the ranges asked for
are long, up to 16 MB (`CODE_WINDOW_BYTES`). The node holds that much while it answers and whoever unpacks
the answer holds it too, a phone among them; twice as far sent 31.5 MB. It is the answer and not its
coding for the reason `/v1/blobs/zstd` is.

`POST /v1/blobs/sections` takes a borsh list of `(BlobId, String)`, a module and the name of a custom
section, under the rules whole-blob reads go by, and answers a borsh list of `node_client::wire::Served`:
a held blob's is a borsh `Option<Vec<u8>>`, the section's payload or none where the module carries no
section by that name, and a blob that is no module is a `Refusal` (`invalid_input`). The node finds a
section by the headers before it (`crates/noded/src/section.rs`) and reads neither the code nor the view
beside it. `program_client::sections` asks here for what a program's code says of itself (its schema, tools, guide or
source), a few kilobytes of a code of megabytes, and reads the whole code of a node from before the route,
which answers it 404. A section, like a range, cannot be checked against the code's id: the node
asked is trusted for it as it is for `/v1/programs`, which names that code, and for the answers read by it.

`POST /v1/blobs/sizes` takes a borsh list of `BlobId`, under the same rules, and answers a borsh list of
`node_client::wire::Served`: a held blob's is a borsh u64, how many bytes its body is. An app says what a
program's code weighs by it, beside the section that says what the program is, and reads none of the code.

An answer can end before the records it counted, by no doing of the node's: a
proxy in front of it ends one whose reader stops taking bytes for a while, as a
git fetch does while git writes (`ops/README.md` says when Cloudflare's does).
So every blob read of `node_client::Client` over HTTP (`blob`, `blobs`,
`blob_stream`, `blob_stream_in_zstd`, `blob_ranges`, `read_leaves`), which git-remote-duck, a node
filling itself, a compute run and the `ducktape` commands all read through, is
one run of records however many answers carry it. When an answer ends part way
the read keeps what came, asks `/v1/blobs/ranges` for the rest of the blob it
was in, and then asks for the blobs after it (`blob_answer_cut` logs each time).
An answer that brought not one byte more ends the read with that cut; a node
that refuses the next request, or answers that it no longer serves the blob, ends
it with that answer. Nothing is timed or counted: a connection that dies without
a word is ended by its TCP keepalive, and that is a cut like any other. A range
cannot be checked against a whole blob's hash, so a blob joined from several
answers is checked against its id before it is yielded, and a caller that asks
for ranges itself does so only where it trusts the node for the returned bytes.
An answer of sections is short, and one that is cut fails the call.
A session's answer (`/v1/session`) is not gone on from: a halo's run whose answer
broke asks again at its node's next head.

A way through the internet can lose so many packets that a connection on it crawls for as long
as it lasts, while one opened beside it goes another way and does not. So a long read never waits
for one connection (`node_client::pieces`). It is cut into pieces of 2 MiB, at most three
connections each take the next, and one that comes free when all are asked for asks again for a
piece still missing, from the bytes that are here; whoever brings its last byte ends the other ask.
Its asks go over HTTP/1.1, where each under way has a connection of its own; over HTTP/2 those to
one server would share one connection, and so one way.
Nothing is timed there either. An ask that brought no byte is not asked again, and the read ends
with its error once no other ask is under way. At most 16 pieces are held until those before them
are here, and the last two of a read may come twice.

`blob` and `blob_body` of `node_client::Client` read so, however the client was made: the first ask
is for the whole blob, whose answer alone says its kind and length, and is let go of after the first
piece; the others are for ranges. `read_leaves` takes runs of leaves as long as a piece, over as many
streams as it is told. A release's files come so too (`node_home::download`): the release channel,
the programs pack, a node's next core, and what `ducktape get` puts on a computer. Each ask names
its bytes with `Range` and, from the second on, the file by the first answer's `ETag` with
`If-Range`. A server that answers with the whole file instead is read over that one connection. A
blob list (`blobs`, `blob_stream`), and with it git's objects and what a node fetches from another,
is one answer at a time.

A blob's roster row
names the programs that hold it. A put holds its blob on a line the program
names (`BlobPut { hash, kind, body, line }`: a path, a slot, or for a one-off
the blob's own id) until a newer put by that program on the same line, or
until the program lets go with the host op `BlobRelease`. `BlobPutAlone { hash,
kind, body }` holds a blob on its own line, until released, and so does every
row written before lines existed. `BlobHold { id, line }` attaches an already
readable blob to the caller's line without uploading, copying or hashing its bytes.
It uses the same replacement and release rules as a put, refuses IDs not readable
from current program holds or held bundles, and changes no upload-bundle custody.
A bundle's custody is its putter's, and only the putter ends it: the blobs program's
`Taken { blobs }` drops each of the sender's own bundles' claim on every listed blob
that stays readable without it (a program holds it), so from then on the blob lives
exactly as long as a program's line does. `Release { from, to, kind }` drops the
sender's own claim, in its bundles numbered `from` up to but not including `to`, on
every blob of `kind` they name, whether or not a program holds it, and returns how
many claims it dropped: a putter lets go of a long run of bundles a range at a time.
A failed frame rolls back its line changes. A program that holds one blob on several
lines holds it while any of them does, and `BlobRelease` lets go of it on all of
them. `BlobReleaseLines { prefix }` lets go, in one op, of every line the program
holds whose name starts with `prefix` (a dropped scratchpad's `scratch/<branch>/`;
an empty prefix names them all), as a newer put on each line would: a blob it
also holds alone or on a line outside the prefix stays. A line's key is its
program's length-prefixed name followed by the line's own bytes, so a prefix is one range. The
prefix is a byte prefix, not a folder: `scratch/b` also covers `scratch/bx/1`, so a
caller who means a folder passes its trailing `/`. The roster row keeps only how many lines hold a blob; each line that holds
it is a key of its own, so a put rewrites one small row however many paths share
the blob, and a `BlobRelease` looks for lines only where the row counts some. Once no program holds it, the row goes, and after that block commits the
node deletes the blob's file, unless a held bundle names it or a program runs it
as code or ran it just before. A block that drops a bundle's claim on a blob, or after
which a code is no longer what a program runs or ran just before, has the node check that
blob the same way. A bundle's
claim counts whatever its custody, so a blob that a bundle
still receipting names stays: a blob goes once no program line and no bundle names it. Every node does this, so a read of a released blob that no held bundle
names answers no blob, the same as a read of an id nobody put.
A row written before rows named their holders
names none, and nothing releases it. A joiner streams only the programs' code,
compiling each beside the ones that still come,
and notes any its source no longer serves. If any is noted and the source's
head has moved, it syncs to the new head, holding it as it holds the first,
writes only the keys that changed since it last adopted (a program whose log
no longer reaches back that far, or one admitted or dropped since, is
rewritten whole), and fetches only the code it still lacks. After clearing the
store's height it takes in every program's log at once, each a step at a time: one
write holds a step's keys and their index rows, the last one the totals too, so a join holds a
step of each program in memory, however large the state is. It writes the height last:
a join cut off
part way leaves a store with no height, which a node never runs, and the next
join clears it and writes it again. Once it has all
of it, it deletes each blob it fetched that the state it ends at no longer
names. A source that refuses code its own tip names ends the join. Every other
blob comes beside the blocks, which a node follows from its start: `run` asks a member
it is linked to (the address it joined at while it is linked to none) for the blobs its
state names and it lacks, as many ids at a time as weigh what a block may, on the RPC
threads. The git objects come first: a block learns each it reads from the one before, and
no line it could be read ahead along names one, so it waits a round trip to the source for
each the node lacks. The list says no more of a blob than its id, so an id of SHA-1 is taken
for a git object's, and the objects of a SHA-256 repository come with the rest. A source reads
the blobs of one stream one after another and runs an asker's streams beside each other, so each page of git objects goes in as many streams as
this node itself runs of one asker at once (`asks_at_once`). Every other blob comes in one
stream, which leaves the source its room. What the streams bring waits in one segment's room
for the disk. A block waits only for the blobs it reads itself (below). An answer cut
part way is gone on from the byte held, and a restart fetches only the
remainder. The blob store keeps the ids it lacks, save one no block reads, which a storage may have in
its place ("Stowed blobs"): a block adds each blob it first
names that is not here and drops each it stops naming, and the state store's
write of that block says the height the list stands at. Beside such a blob it keeps the kind
and the length the network told of the body: a hold of a blob no program holds yet takes both
from its upload's custody, which a quorum of the validators checked against the body before
they receipted it. So a block that asks only what a blob is (`BlobStat`: the blobs program's
`Taken`, a put of bytes the network has) is answered from there while the body is to come,
as on a node that has it, and only one that reads the body waits. Of a blob its state named
before the node took that state over nothing was told, so such a question waits for the body
too. A blob the disk damaged joins
the list before the store lets go of it. A blob is left off the list as
here only once its bytes are synced, so a power cut loses none unlisted. So a start reads the whole
roster only when the list does not stand at the store's height: after a join, a
rebuilt blob index, or blocks an older release applied. It writes that list a batch at
a time and says that it is whole last (`lacked_blobs_listed`). The list is of one state: one
taken over begins it again, and whoever still looks the state before it through adds nothing
to it, never says that it is whole, and is told to ask again. `blobs_filled` logs how
many blobs the node asked for, how many landed, how many the source did not have
(`unserved`; whatever needs one of those asks the members for it) and the seconds it took.
A node that re-adopts a state drops the fill it was in, so the re-adoption has the disk
and the source to itself, and then fills the state it brought from its first blob. A follower
asks its source in one stream for every blob a block's puts name that it lacks as
the block arrives, before it applies it (`blobs_batched` with `cause=put_landed`),
so a bundle's bytes move from the block that puts it on. A source still fetching a
blob it is asked for, including one of a bundle put but not yet held, holds that
answer until the blob lands, for as long as some blob the stream lists lands within
a block time of the last, after which the rest of that stream answers at once, so
a follower's stream carries the bytes as they reach its source. A block that reads a blob
the node still lacks asks the source for it in a stream of its own, and in another for every
other blob of the open bundle that names it, in the order they were put, and every blob
the node still wants from the bundles it applied and does not hold
(`cause=block_missed`); the source's own hold ends each stream. A blob such a stream already
carries is not asked again, save the one the block stands at where that stream has others to
bring first: the block asks for that one itself too. The block waits for that one blob and goes
on with the first to land, while the rest of the bundle keeps coming. So bytes the block does
not read never hold it up, however long they take to reach the source or this node, and one that
reads a whole bundle in the order it was put goes at the pace of the stream, not
a round trip per blob. Only a blob that answer
leaves unheld (the source did not serve it, the stream failed or the blob did not
install) is then fetched over halo and from the source, as a node with no source
fetches every blob. A blob asked for so also says which are read next, since a program
reads what it holds in the order of its lines: in a stream of its own the node asks for
those it lacks on the lines to either side, the nearest first, as many each way as a list
the node answers holds (`cause=read_ahead`). That is a guess, so no block waits for it: one
that reads a blob on its way there asks for it itself too and goes on with whichever lands
first. The stream ends once it brought as many bytes as a block may weigh, and the next begins
at the blob missed last by then; a re-adoption drops it with the fill. So a walk
over old rows waits a round trip for a run of them, not for each. The block goes on once a read
finds the blob, before the disk has it for good: that sync also takes what a fill has written, and
a stop that loses the blob finds it still on the list of what the node lacks. It goes on from that
read, so it runs
once however many blobs it lacks. The node logs the first one a block waits for
(`blob_unavailable`) and, as the block ends, how many there were and how long they took
(`blobs_awaited`), and it hears its commands meanwhile. A program's code is read before the
block's first frame: a block that lacks one, and one a state was taken over for, begins
again. The node's connection to the address it joined at has OS TCP keepalive on
(45 s idle, 45 s between probes), so a source that dies without closing fails its
stream and the block goes on to halo. A hold the source failed to answer is asked
again every block time.
What a stream brings lands while the stream goes on, all that came during one landing in
the next with one sync of the disk, and a stream faster than the disk waits once 16 MiB
of it have not landed. A blob another fetch is still pulling lands too, and ends that
fetch. The fill goes past each blob the source no longer serves. As it lands a blob
that the state no longer names, it marks it as a block marks what it releases:
the store's own thread deletes those the state still leaves unnamed. So a release that
landed while a blob was on its way leaves no file, and a block that put the
same bytes again keeps it. `POST /v1/blobs/missing` takes a borsh
`noded::wire::MissingAsk` (`after`, `limit`, at most `MOST_LISTED`), looks at that many of the
blobs the state names, and answers the ones this node lacks and the `next` to read on after; it
holds every blob once every page to the last (`next` none) lists none missing. A source that does
not answer is asked again every block time (`join_unanswered`, logged on the first try and every
tenth), and one whose link ends gives way to the next member that holds one. While no member is
linked and the node joined at no address, it fills nothing and applies its blocks: a founder alone
in its network has no one to ask. New program
code is a bundle of kind `program`: the programs role schedules only code the
blobs program reports held. `POST /v1/blobs/held` answers, for a list of ids,
one bool each, whether the network holds each blob (a `$blobs` roster row, else
the blobs role), without reading any blob: a client that keeps blobs it read
asks it before showing one again. A node still fetching a blob the network holds
may yet answer a read of it with not found.

`submit` pools the frame and prints its id; the block that carries it
decides its outcome. The node runs a frame before its block only when the
submit asks with `--preconfirm`, or the frame is from outside (below): the frame's writes then show in the
preconfirmed layer, the node runs it again after each block until a block
carries it, and the receipt `submit` prints is that prediction, not a verdict.
Over a new block the layer is shown once it holds again what it did. While parties take
turns (above) it waits for no party past its share, whose writes come back in its
turns, and is shown as far as it came when the next block is there first.
Its writes show in the flushed layer (`Layer::Flushed`) too when its program
names its op in the `ducktape.flushes` section of its code: that layer is the
confirmed state and only those frames' writes, as an app redraws from it.
The prediction runs over the newest block the node has finished applying and
the other frames to be predicted that go before it into the next block, so it can be
answered while the next block is still being applied, and that block can change the
outcome. The frame goes into no block and to no validator before it is predicted, and
whoever asked hears the prediction once the layer shows the frame's writes, or why there
is none. The node predicts one frame at a time and looks at what else is asked in
between: a frame waits for the predictions of those before it and no others, and one
submitted without `--preconfirm` for none. After each block the node checks every frame
it holds again and drops the ones no block may carry any more; a dropped frame never
shows in `/v1/tx`.
`submit --land` waits for the verdict instead: it opens the `/v1/changes`
socket on `$recent`, submits the frame to the pool through `/v1/submit`,
prints `pooled <id>`, and reads each new block through `/v1/block` until one
carries the frame. It then prints `landed <height> applied <output>` or
`landed <height> rejected <reason>: <sentence>` and the receipt's events, or
`unlanded` once the chain passes the frame's anchor window with no block
carrying it, which is how a frame dropped at the check ends.
An op that calls a program which answers later, or that reads a file's bytes, is not over with the
run its block gave it: its receipt says `applied` while the op waits, and may still be refused. The
state tells a program that waits on such a call how it ended, but the key that signed the op is no
program, so the node keeps that end for it (`/v1/tx/end`, below). `submit --land`, `op --land`
and `ducktape mcp` never hold on for it. They answer as the frame lands, with `under_way` and the op's id in
place of an outcome, and `ducktape ended <id>`, or the tool `network_ended`, says how the op stands
whenever somebody asks: `under_way` still, or the block it `ended` in and what it returned, and it
fails with the reason where the end is a refusal. This is about the op's own run alone. Work that a
program goes on with after its op returned, as forge does with a merge in its line, is that program's to
tell, by a query of its own.
With `--preconfirm` too, `submit --land` asks for the prediction in that
one submit and prints it after `pooled <id>`, then waits for the same frame's
block, so the frame is pooled once; a second `submit` would sign and pool a
second frame. `op --land --preconfirm` answers the landed JSON with the
prediction under `preconfirmed`.
A frame predicted to fail is still relayed and waits for a block, save one from outside. `blob put`,
votes, `ducktape halo` and `ducktape clear-halo` never preconfirm. `ducktape logs <program>` prints what this
computer keeps of a placed program's log and asks no node. `ducktape logs` alone,
`ducktape log-filter`, `ducktape metrics` and
`ducktape shutdown` operate the node; the mutating ones are signed with the
node's own identity key. Each verb's
`--help` carries the rest.

**A closed network carries nothing from outside that it would refuse.** A refused frame stands in
its block like any other, and a network that answers its own alone keeps nothing for anyone else. So
there a frame whose key is neither an account's nor a member computer's (`readers::is_outside`, by
the judge of its reads) is predicted whether or not its submit asks, goes into no block and to no
validator before, and leaves the pool where its prediction refuses it (`node::Source::Outside`). The
submit is then answered with that refusal, as for a frame no block can carry, and the preconfirmed
layer is as if the frame had never come. What lets a key in applies, and lands as ever: an invite, a
request to join, a computer that lists itself. One that applied when it came stays, whatever a later
block makes of it. What a member hands over is that member's, and not judged again.

`/v1/health` answers JSON for an agent or a person asking whether
the chain is slow and why, with no pass where the network answers anyone. It names the node that answers by
its key (`node`), since what it counted is its own and a halo asks whichever node it is linked with; the tip
(height, time and age), the block
rate from `since` up to now (`?since=<height>`, else one epoch back, and no
earlier than the block time in force began, which `rate.since` says) against a
floor of 0.7 of the rate that block time aims at, which is the floor watch alerts
on, and each block from `since` on that the writer took longer than a block
time to apply, with its `apply_slow` phases and slowest frame, and for a
slow commit its slowest step (`commit_step`: the blob store's lookups, record
encoding, large-blob file, record write, segment roll, lock wait or fsync, the state store's
write, or one program commitment's merkleize, apply, commit, prune or reader,
with that program; a block's commitments take turns on one thread, so a step's time holds what
the others did while its own reads were on their way), and for time spent outside its frames the slowest step of
executing (`execute_step`: the program roster refresh, hooks, frames, batched
hooks, scheduled runs, expired reads with the answers still owed, or the epoch record) with the slowest
scheduled entry that ran (`scheduled`: entry id, target program, time), and where its runs spent
their time inside them (`inside`: the program with the most time of its own, all programs' own
time, and the time spent waiting on state, blobs, queries into other programs, loading code,
freezing or thawing parked runs and making or dropping the instances runs ran in; what executing
spent beyond these was charged to no run), and
the time after the commit spent marking the blobs that block released
(`releasing_ms`; the store's own thread deletes them, in no block), apart from
verifying. It sums the time inside runs over the slow blocks it answers, by program (`programs`,
most time first): each program's own time, and what it waited on state, blobs, queries, code
loading, parking and instances while it was the program running; a wait while no program ran is in no row. A
program that answers another's query is charged for its own part of it. The twenty kinds of frame those
blocks spent most on stand beside them (`frames`, as `applied.counted` tells them below). A kernel namespace is
named as people read it (`abi::KERNEL_NAMES`: `$reads` as `kernel/reads`, `$parked` as `kernel/async`, and so on) on the
way out; its state key keeps the `$` name, the tally counts by it, and the programs role takes no
id under the kernel's owner `kernel/`. It tallies
every slow block the node still remembers by slowest program (`by_program`:
how many slow blocks each program's frame was the slowest in, the longest of
those frames as `max_ms` and their sum as `sum_ms`, most time first): the node keeps,
in memory since its start, as many slow blocks as its log ring holds lines.
An ordinary block is told there too, in sums since the node started (`build.started_at`), so a program
that grows slower is seen long before a block does: `applied` counts the blocks and the microseconds the
writer took for them, whole, executing and committing, every part of them by what it is within
(`steps`), and by program its runs and their own time and
waits (a query it answered another program is a run, and so is each part of one that parked); `queried`
counts by program the `/v1/query` asks answered, how many ran out, their fuel and the most one burned.
Two answers taken one from the other tell what the time between them cost, and a node that started anew
begins at zero. `memory` names by program the most memory one of its runs held since the start, tables
with it, most first (`most_bytes`): whatever the run was for, a block, a query of a client's or of the
node's own, or one a program asked through `$reads`, since the network's memory limit holds each of
them. A network that votes such a limit chooses it above the most it reads there, for a run that needs
more than the limit is refused. It is no sum, so two answers do not tell what the time between them held.

`/v1/health?counted=<lists>` tells the same blocks by kind of work too, in `applied.counted`. `<lists>` is
any of `frames`, `runs`, `questions`, `tables`, `queries`, `routes` and `stored` with commas between, and the answer holds those alone, so a
reader takes no more than the question needs. `&program=<name>` keeps in them only what is one program's,
which the answer then names: its own frames, runs and tables, the questions it asked or was asked, and the queries it answered. No
list is cut short, since a row missing from one of two answers would spoil what the one less the other
tells. A name that no program runs under, and none has since the node started, is refused, so a wrong name
never reads as a program that did nothing, whose lists are empty. A node from before these counts refuses the question.

A row of `frames`, `runs`, `questions` or `queries`, and `applied` itself for whole blocks, tells beside how many
there were and their time together how many of them took how long (`spread`), since a slow few leave an average
almost as it was. It is a list of `[bucket, count]`, lowest first, of the buckets that hold any: bucket `n` holds the
times of at most 2^(n/8) microseconds that the one before it does not (`abi::spread`, where a program finds the same
buckets in whole numbers), so what 95 of 100 stayed under reads to within a tenth, and Prometheus and OpenTelemetry take
them as they are. The counts add up as the sums do, so two answers taken one from the other tell the spread of the
time between them. A node from before it tells none. Each list has its most first:

- `frames`: each kind of frame by how it came (`sent` signed, `booked` with the scheduler, `hook` as a
  hook told what the block's frames did, or `owed`, the answer or reply that an earlier one left), how many,
  and the time of all they ran. A booked frame stands in no receipt of its block and is told only here. No
  frame's time is in another's, so the times add up.
- `runs`: the runs those frames were made of, at any depth, by program and what it was called for, with
  the time that was theirs alone, split as a program's is. `refused` is how many of them answered a refusal or
  faulted; one that was undone since the run that caused it was refused is not among them.
- `questions`: each query a program was asked while a block ran, by the program that asked (none where the
  kernel asked between runs): how often, how many of those were answered with what the block had kept
  (`again`), how many it had asked before and ran again, since rows the answer stood on had been
  written (`anew`), and their whole time.
- `tables`: by program and key prefix, the keys and scans the program asked for, the rows its scans gave,
  and the rows its blocks left written, how many of those were not there before (`added`), and deleted, with the
  bytes of their keys and values. A row that came and went inside one block is neither. What the kernel reads for itself is in no row.
- `queries`, which is no block's work and so stands beside `queried`, not in `applied.counted`: each query the
  node ran apart from its blocks, by its name, by who asked it (`by`) and how (`way`): how many, how many ran
  out of fuel, their fuel and time, and the most that one took of each. `by` says a kind and never who, since
  who reads what is told nowhere: an `account`'s key or reader key, a `halo` of a member or a coordinator, the halo of a linked
  `network`, a `stranger` (a key nobody here is known by, or none), a `program` through `$reads`, or the `node` itself, such as
  to judge who may read. `way` is `once` for one asked for one answer, `standing` for the first answer of one left on
  `/v1/watch`, `rerun` for one that ran again as something it had read was changed, and `same` for a rerun
  that answered what it had last answered, which nobody needed. The time runs from the query's start to its end, with what it
  waited for the disk. What a query asked other programs is a part of it. A scan runs no program, and what the
  writer asks the roles' programs as it goes from one block to the next is the writer's time: neither is in a row.
- `stored`, no block's work either, so it stands beside `queries`: how many rows each program that runs keeps at the
  tip, and the bytes of their keys and values, as the state store counts them (`state::Totals`).
- `routes`, no block's work either and no program's, so it stands beside `queries` and `program=` leaves it whole: what
  answering each HTTP route took, by the same `by`: how many answers, their bytes as the route made them (`bytes`) and
  as they left (`sent_bytes`), and the processor time of the threads that answered it (`cpu_us`), of which
  `coding_cpu_us` went into compressing them in brotli or gzip. An answer a route makes in zstd is that route's own work, so its
  bytes are the same both ways. It is processor time, so it leaves out what an answer waited for, where a
  query's `us` holds it, and the queries a route ran are in both lists. A websocket counts as one answer and is told
  as it goes: `/v1/session` has the work of the session itself and all the bytes it sent, while each ask made over it
  stands under its own route too, with its own time. `stranger` holds whatever nobody signed, what an ask let go
  before its answer took, and a session's own work until a signed follow stands on it. The route `unrouted` holds
  the asks of a path no route of the node takes, the artifact host's own (`/sw.js`, `/pages`) among them.
  The row with no route is what the threads that answer did for no ask, such as framing
  the connections, the tasks a live session runs and adding up these counts, so with it the rows hold all the time
  of those threads. What the pool does with a frame is on a thread of its own and in no row.

An op, a query and a table have the name the program's own code carries for them (`ducktape.schema`), an op
or a query it names none for has its tag (`#7`), and what the kernel calls programs for has the kernel's word
(`call` says which of the three). A frame sent to a name nobody runs under names no program. So a program that
moves old rows a few at a time shows as the op that moves them and the tables they leave and enter. A
block counts by tag alone and hands its counts to a task that names and adds them up, so it waits for none
of that; no count is in a block or a row, and no two nodes' need agree.

The answer also names the build's commit (`DUCKTAPE_COMMIT` at compile time, which
the node image sets from its `COMMIT` and `ops/release-ducktape.sh` from the
core commit it builds; `ducktape --version` and `halo --version` name it too),
when the node started and at which
height, every member with the newest height it signed, the roles, and the
blob store (`blob_store`: its segments and their bytes, the live and dead bytes
in them, its records, the large blobs kept as files of their own with their
bytes, the bytes of released blobs still here as far as the sweep weighed them
(`released_bytes`), and the height the lowest hold keeps those from (`held_from`), whether
a signed one or the state of a block somebody still reads), the requests under way
(`requests`, the one that began first on top: by route, and by the halo that asked over its
link where one did, how many are open and the tip this node had as the oldest of them began,
`oldest_began_at`; where `held_from` stands still while the tip moves on, the request that
keeps it began at that height or soon after), and the activity index (`activity`: `opening`, `open` with the heights it holds, or
`failed` with `why`); a segment is rewritten once its dead bytes reach its live bytes. Agents
read it through the egress service that fronts the node's own HTTP. Every
fact in it but the blob store's counters, which are this node's own disk, what its blocks and
queries cost it and the requests it is answering is public on other routes already.

`/v1/watch/<program>[?keys][&flushed]` is a WebSocket that carries what
`/v1/changes/<program>[?keys]` carries, plus standing queries. The client
sends borsh `Watch` frames: `Ask { id, frame }`, with a query frame signed as
`/v1/query` takes it (under `ducktape:query`: an op's signature is refused, so
no standing ask is also a transaction), and `Drop { id }`. The node checks the frame and its
anchor once, by the blocks it has applied as `/v1/query` does whatever layer the
socket watches, runs the query on the confirmed layer as the frame's signer and
answers `Pushed::Answer { id, height, outcome }`. What the program refuses, or the
judging of who may read it, stands as an answer does, on what the refusal was read
from, and is told as a block tells it: in the `answers` of a `Pushed::Block`, or a
`Pushed::Flushed`, that holds no writes. A refusal in a `Pushed::Answer` is of an ask
that does not stand: its frame is not proven, its anchor is not fresh, or the follow
has no room. A follow stands at most `MOST_LISTED` queries, whose payloads together
are at most what one submission carries, and refuses the next `capacity`. A
standing query always runs on a budget, so one that never ends cannot hold the
node: `load.query_fuel`, else the network's fuel for one frame, else, on a network
without limits, the fuel `Limits::default()` founds a network with. One that
spends it is `Outcome::Moved`, so a node that serves this route stands every
query it admits and no network leaves its clients to ask each one again at every
block. While the query runs, the host records what it read: each key it
got (a missing one too), the range each scan covered (up to the last key when
the scan filled its limit), each program it read whole (`Root`), what every
query it asked read, and the code of each program it ran. For each block that
writes the program or moves an answer, the node sends one
`Pushed::Block { height, root, writes, answers }`: `answers` holds each
standing query whose read set the block changed, run again at that block's
view, whose answer or refusal differs from the last one sent. A row that a block writes as it was, or that comes and goes
inside one, runs no query again; a `Root` moves with every block that writes to its program. A socket holds at most one
unsent block: until the client can take it, newer blocks merge into it (their
writes joined, the newer value winning) and no query runs again.
`Outcome::Moved` says the node could not run the query (out of fuel, code it
lacks, a host error, or no room for it among what its signer has waiting here)
and the client asks it itself. A query's clock is not a read, so a query whose
answer moves only with time is not run again.
With `flushed` the socket watches the flushed layer instead, and only keys
cross it: each frame the node predicts whose op flushes is sent at once as
`Pushed::Flushed { height, writes, answers }`, `height` the block it was
predicted over; each block is sent once the pool has rebuilt the layer over
it, holding only the keys whose value differs from what the socket was told,
the keys of a dropped frame among them; asks and reruns read that layer.
While parties take turns the block may be sent before all of a crowd's frames are
predicted again, and their keys follow as they are.
A key a block writes as it was predicted moves only the standing queries that
read it as of the last block (`CommittedGet`, `CommittedScan`), that read its
program's `Root`, or that the node could not run; those run again.
Pings are as on `/v1/changes`, the epoch cut is judged as a session's, by the one
message being written, and a frame that is not a `Watch` ends the socket.

`&prefix=<hex>` (any number of them) narrows a watch's `writes` to the keys
under those prefixes. The reader of any watch is judged again at every block, which
closes the socket with the refusal once it may no longer read the program. A confirmed watch opens on the newest confirmed view the node
holds: the socket takes it at once, before any later block, so a watch opened
on an idle node is pinged at that height and does not wait for the chain to
move. `&seed`, given with a prefix, sends first the entries under every prefix
as `Pushed::Seed { height, entries }` pages, read at the view of the first
block the socket takes (on the confirmed layer, the view it opened on), then
`Pushed::Seeded { height }`; that block's writes are in the seed, and every
later block comes as before. A node that serves this names `follow` in
`/v1/capabilities`.

`/v1/capabilities` answers, as borsh `Vec<String>`, the names of what the node
serves beyond its contract, all kept in `crates/node-wire/src/capabilities.rs`.
A client uses a capability only when its node names it and passes over a name
it does not know, so a newer client never sends an older node a value it
cannot decode. `flushed` is the flushed layer: `Layer::Flushed` in a query and
`&flushed` on `/v1/watch`; `lane_call` is `/v1/lane/call`; `session_follows` is
`Heads`, `Follow` and `Watch` on `/v1/session`, and `session_lanes` its `Lane`;
`tx_find` is `/v1/tx/find`; `blobs_ranges_zstd` is `/v1/blobs/ranges/zstd`,
`blobs_sizes` is `/v1/blobs/sizes` and `tells` is the routes under `/v1/tells`.
A node from before the route
answers 404, which a client reads as no capabilities.

`POST /v1/lane/call` takes a borsh `noded::wire::LaneCall` (`node`, `lane`, `meta`,
`body`): the node opens one halo stream on `lane` to the node key `node` with
`meta` as its hello's meta, writes `body` and finishes, and answers the bytes
the far end writes before it finishes, whole. Each way carries at most
`BLOCK_BYTES`, what `/v1/submit` takes; a longer answer is refused
`capacity`. A lane the table does not list enabled is refused `not_found`, one
capped `Critical` `invalid_input`, and a key the node neither seats nor holds
a link to `wrong_state`. The node keeps nothing of a call: who may call and
what the answer holds are the far end's program's to say.

A run writes only streams it was handed or opened, so what one run makes reaches the
listeners other runs were handed through a feed (`crates/halo-node/src/placed/feeds.rs`):
bytes a run says under a name of its program's choosing with `LaneAsk::Say`, which the
halo keeps in memory from the first until that run ends, a block's bytes at most, and says
nothing of to anyone unless a run lets a stream hear them. `LaneAsk::Hear { feed, stream }`
does: the halo writes the feed on that stream from its first byte, waits on where no run
says it yet, and finishes the stream as the feed ends, while the run that let it hear ends
and leaves its place among the placement's arrivals. A listener that reads slowly holds
back neither the run that says the feed nor another listener, and one that leaves is
forgotten. A name is one run's from its first `Say` until that run ends (another's is
refused `wrong_state`), and an ended feed is forgotten with its bytes, so a stream let
hear it after waits for the next run to say it. Feeds and their listeners are the slot's,
so a Set of its code ends neither.

A halo answers plain HTTP for a lane at `/v1/lane/<lane>/http/<path>`, its door: any
method, headers and body, from any HTTP client. The door stands at the halo's own HTTP address, and
at the node's for the halo a node runs in its own process, so the address a client talks to the node
at is the one it gives for the door. Whoever reaches that address reaches the door of every lane a
placement on that halo binds, with no key asked: the placement decides what an unnamed caller gets,
and one that answers no HTTP ends without reading the request. No door stands on the `ducktape/halo`
lane, so a link to a node reaches none. The halo hands the request to the placement on
this halo that binds `<lane>` as `Arrived::Http { stream, asked }`, `asked` being an `HttpAsked`
(method, the path after `http`, query, headers). The run reads the body on `stream` with
`LaneAsk::Read` and answers by writing an `HttpAnswer` (status, headers) framed by its length as
a little-endian u32, then the body, and finishing; the halo streams that body back as the
response, and the run ends when the client leaves, which a request body that breaks off says as
well: a run never takes one for whole. A lane no placement on this halo binds answers
404: the door never forwards a request to another node, so only the nodes the lane's placement is
on see what a request carries. A placement that stopped, or that already holds all the requests it
can and waits for none of their clients, answers 503 at once, and one that finishes without an answer
head, or with a status or header HTTP cannot carry, 502. A request it let go for the next is answered
502 too: clients that send or read slowly keep nobody else out. An answer that had begun as its run
was dropped, or failed before it finished it, breaks off at the client and never ends as a whole one.
`/v1/lane/call` keeps
its own route through the halo to its node.

`POST /v1/blocks/facts` takes a borsh `noded::wire::FactsAsk` (`before`,
`limit`) and answers a `FactsPage`: each block's facts, newest first, with the
count of its transactions in place of them, and `listed_from` as `/v1/blocks`
has it. `POST /v1/txs` takes a `TxRange`: the transactions older than the place
`before` names (a block's height and a position in it; none reads from the
newest block) down to block `oldest`, newest first, only those sent to `target`
when it is given. Its `TxPage` answers them as `TxSummary` rows: where each
sits, its signer, anchor, target and size, and whether it applied where the
node kept its receipt, never its payload, events or nested receipts. A page
holds at most `limit` rows and reads at most `limit` blocks, and `next` is the
`before` that reads on, none once the range is read. Both routes answer at most
`noded::wire::MOST_LISTED` (1025, the blocks the history keeps) whatever
`limit` asks, as `/v1/blocks` does, whose page also ends before the block that
would take it past `BLOCK_BYTES`, one block at least; its reader goes on with the
last height listed as `before`. A list reads its rows through these two, and `/v1/tx` opens one
transaction whole.

A borsh record a node or a halo keeps on its own disk outlives the release that
wrote it, so each is `stored::Stored` (`crates/kernel/stored`): the state's
pending row, each namespace's totals, the height of a store that holds packs, the
core that worked on a store last, the roots it keeps from before a cut and the head
of a pack of its op logs, history's block summaries, closes, openings, set changes,
first protocol decision and what became of the ops that wait, the activity index's frames and refusals, the workspace's
`network`, `anchor`, `protocol`, `open-founding`, `coordinators`,
`coordinators-told` and `known-network` files, each network an introducer remembers (`remembered/`) and what the
links it carried took of a day (`carried-of-a-day`), those that stood as it left for a later core (`stood`), the light
node's trust, the lanes table in a halo's peer
book, which cores the workspace ran and accepted (`core/node.moves`,
`core/halo.moves`, `core/accepted`) and a confined run's `asked` and `ended`. A
record of layout 1 is its bare borsh bytes; a later
layout starts with a mark and its number. A change to a record's shape raises
its `LAYOUT` and reads each earlier one in `older`. A record has a type of its
own, never a reply's or another wire message's: history keeps a block as
`Summary` and the routes make `Finalized` from it. What it takes from elsewhere
is evidence, kept as it was checked: a block, a certificate, a root, a proof, a
trust or a rules bundle, so a change to one of those is a change to the record.
No record goes to a layout the core before cannot read while a node may still go
back to that core (`AGENTS.md`, Live contracts).
The bytes of each layout are committed with the tests that read them, most in a
`layout_1`, `layout_2` or `layout_3` folder beside them. An older release that meets a layout it does not
know refuses the record by its number.

Four kinds of file and row are outside this. A JSON file is read by its field
names, so it grows by a field (the peer book but for that table, a kept
command's record, what it has open (`shown`), a run's leases, its keeper's steps, the cache's manifest, a
coordinator's `updates.json`). A bare height, count, position, blob id or draw (a command's `address`) has no shape
to change
(`core/<version>/node.blob` is one), nor has the digest beside a kept compiled
module, a file that says in one word how a store was left
(`<network>-marshal.mark`) or the name of a staged upload (its blob, the last block
that can land its put and its number), which a start removes where it reads otherwise. What can be made again is: a snapshot that does not
read is left for a new one, the blob index and each commitment's index are
rebuilt when their `LAYOUT` is another, and the blobs a halo keeps of its reads
go as it starts. Commonware's own journals are its to
read.

A node keeps the block history of its tip and the 1024 blocks below it (each
block's summary, where each transaction first landed and the payload of each
transaction a block ran) in a store of its own under `history/` in the
workspace: keeping a block lets go of the one 1025 below it, so `/v1/blocks`
and `/v1/blocks/facts` list from the window's bottom (`listed_from`), `/v1/txs`
reads nothing below it, and `/v1/block` and `/v1/tx` answer not found below it. A node keeps a
block it applies in that history before its status, tips or change streams announce the block's
height, so every height it announces for a block it applied is one its `/v1/block` answers. A node
that re-adopts a state from another source announces that state's head before it keeps the head's
block, and never keeps the blocks it skipped, so `/v1/block` answers not found for those heights; `listed_from`
then starts at that head, so every block from it to the newest is kept. The same store keeps crosspond's epoch-close and
epoch-opening records, which the window does not drop: the block writer deletes
the ones a node with no linked network no longer needs, and the crosspond relay
deletes the ones no linked network needs. The block read routes read it from
snapshots, so no read can hold up a block. The
node keeps its blocks in a compressed archive (zstd's default level).

`POST /v1/tx/find` takes a borsh `noded::wire::TxFind` (a transaction's hash, and `most`, the largest
payload to answer with it) and answers a `TxFound`: the transaction where it first landed, and
`covers`, the unbroken run of blocks the node keeps and read for the answer. `/v1/tx` answers the
same none for a transaction no block carries and for one in a block the node let go of or never
kept, so a client signs an op again only on a `TxFound` that found nothing and whose `covers` holds
every height the frame before it could land at (its anchor's height plus 1 to plus 256). Past that,
whether the frame ran is unknown.

`POST /v1/tx/end` takes a borsh `noded::wire::TxEndAsk` (a transaction's hash) and answers what became of
an op that waited past its own run, as an `Open<TxEnd>`: `Waits`, or `Ended` with the block it ended in and its outcome. It
answers none for an op that was over with its own run, and for one it does not know of. A block tells the
node which of its submissions wait and how the frames nobody waits on ended (`host::Applied`), and
the history store keeps both (`crates/noded/src/history/ends.rs`): the op that waits for as long as it
does, its end until the end is 1024 blocks old. Those rows follow the blocks one after another. A node
that took a later state, or kept a block it did not run, drops them at the next block it runs, since an
end may have passed that it never heard. The state holds none of this, so nodes may differ in what they answer.

A node keeps its blobs under `blobs/` in the workspace. A blob of up to a
block's 16 MiB is a zstd record in an append-only segment file (`blobs/seg/`),
and a release appends a tombstone; a segment whose released bytes reach its
live ones is copied forward and deleted on the next block. A larger blob is its
own file (`blobs/big/`) of independent zstd frames of 1 MiB with an index at
its end, so a range read decodes only the frames it covers. A blob's bytes are
checked against its id once, as the node keeps them; a read checks each record's
and frame's own checksum. A read goes into memory its own thread touched first
(`disk::read_at`). Where a system call fills a page no thread has touched, Linux
maps that page under the one lock over the process's memory, so a read of one
frame would wait up to 256 times behind the queries and compiles that map and
free memory of theirs. A record is whole, in zstd frames of 1 MiB, or a delta;
a segment's record of any other form is damage. A blob whose bytes fail those
checks is not here (`blob_damaged`): its row goes, reads answer that the node
lacks it, and the node fetches it again from a member that holds it, as any blob
it lacks. A segment that is gone, or that the disk does not read, is the same
finding.

Where each blob lies, the tombstones still needed and each segment's accounting
are rows of a database of their own (`blobs/index`), committed only after the
segment bytes they name are synced. The segments are what the store holds and the
rows are laid from them, so a database that fails its own checks is set aside at the
next open and its rows are laid again; its damage is never the state's. One that opens
before the newest segment there is has lost rows without saying so, and is laid again
the same way. A file the rows stop naming, such as a
segment a tidy drained, is removed only once those rows are written, and a row
records it until then, so a start removes what a stop left. A start reads the rows and only the segments
a stop can have left ahead of them, not every segment it retains. A larger blob
is found by its own file's header, and one still being written lies in
`blobs/.framing`, which a start removes. A start that finds no laid rows lays
them by scanning the segments.

The tidy thread also packs the segments, 2 MiB of
records a round whatever the machine's speed: it rewrites a record as a zstd delta against a similar
record of the same kind already held (chosen by the smallest hashes of the pieces between its line feeds
and NUL bytes, cut alike whatever the kind, for the store knows no kind's format;
never more than 10 deltas from a whole record) where that saves a tenth. A run pays for a blob by its
length, so a blob is kept as a delta only while it is at most 1 MiB and the blobs a read decodes under it are at
most 16 times its bytes. The tidy thread looks once at each record a tidy or a
pack wrote, a bounded batch a round, and lays whole a delta that is past either bound, as an older build's may
be. A row keeps how far it has looked, so what an older build writes after that is looked at when a newer one
runs again. Once after each start the node logs `blob_refit_ended` (`ducktape::blobs`), when every delta it
holds has been looked at. A
blob's id, kind and bytes never change: a delta is written only once it rebuilds
its record's frame exactly, and a read rebuilds the frame through its own chain;
a reader (a program's query or op, or one request for ranges or sections of blobs) holds the
record or frame it decoded last until a range falls outside it, so its ranges in
one piece decode it once; peers and state sync get the original bytes. A
removal of a blob some delta still names as its base waits, marked doomed by a
row of the blob index, until its last delta goes. Then the sweep asks the state
about it again, as about any marked blob: a doom is a hint, and one that a stop
kept or brought back deletes nothing the state names. A start buries nothing by
itself. What packing remembers to find a similar record is
a ring of the newest 131,072 records it read, so its memory does not grow with
the store. A history of 196,253 git objects (this repository's and the programs
repository's) packs from 1,103 MB of records to 328 MB, where a packer that
remembers every record gets 327 MB.

A node keeps each program's compiled module under `images/` in the workspace
(and a halo the code of its slots, under `images/` in its home),
on the engines its blocks and queries run on. A network with limits, which a founding
sets, runs both on the engine that meters, `Bounded`, and keeps what that one compiled alone. One
without them runs its blocks on `Counted` (one still below the height that begins at, on `Native` until
then) and its queries on `Bounded`, and keeps them all. Once a vote lifts
the limits, a code compiled on `Bounded` alone runs on that module, which counts the same depth and charges
nothing in a run without limits, so no block waits for a compile; the next start compiles it on `Counted`. A
network founded with a frame budget of its own keeps both at all times, since each engine's code burns another
amount of it. A module lies
in a folder named by the fingerprint of the wasmtime engine that compiled it
(`Engine::precompile_compatibility_hash`), as a file named by the code's blob id
and the sha256 of the wasm it compiled, with its own sha256 beside it in a
`.sum` file. An engine that counts a run's depth compiles the code rewritten, so
a `.rewritten` file beside them says which wasm that was, by its sha256, and how
much native stack its runs need, with its own sha256. It is named by the source
of the rewriting (`crates/kernel/runtime/src/depth.rs`) and of the measuring
(`frames.rs` beside it) and the exact releases of the crates that rewrite, and by
nothing else. A build that rewrites or measures a code differently reads none of
an earlier one's and writes its own, compiling only wasm no module is kept of,
and any other build reads them all. A start finds the module by that note
and maps it: it neither reads nor rewrites the code, and only a code the node has
not run before compiles. A start loads the codes the programs run and those they ran just before
together, each on each engine beside the others, as many at once as the computer has cores.
A join compiles the codes as they come, as many at once as well, and maps what that left once it has
them all.
A kept module that does not read, or whose bytes are not its digest's, is compiled
again and replaced, and a folder that takes no file (`module_unkept`) leaves the
module running from memory. Where a process allocates from the system's
allocator (every halo, and a node anywhere but on Linux GNU), what a compile
freed goes back to the system as it ends, since that allocator otherwise keeps it
for as long as the process runs. A founding compiles all its codes, as many at once as the computer has cores,
before its first block. After that it happens beside the chain, in the node's preparing worker
(`crates/noded/src/preparing/`): when the programs program moves it asks which
changes that bring code were asked for since it asked last (`Waiting`), and for
all that wait once another program fills a role, and it has each of their codes,
one that runs already too, compiled for every engine the network
runs code on, by a process of its own (`ducktape prepare`, hidden: one thread, the lowest priority, the wasm
on its stdin). The process writes the modules here, or the refusal of a code that
is no valid wasm (`.invalid`), and where the node is seated the node then signs. A
valid code that this computer's compiler makes no module of is kept as that
(`.unmade`), and the node does not sign it. The bytes one
process may hold are the network's `preparation_memory` setting, 1 GiB
(`abi::kernel::validators::PREPARATION_BYTES`) until the vote sets it: a node with
more to spare must not sign what the others cannot prepare. One that asks for more
ends, and the node does not try that code again until the setting or its engines
change. Nothing stops one for the time it takes. What the validators' vote brings
and code for a program that fills a role are prepared one at a time apart from
all others, so no account's code holds up the network's own repair. In each of
the two lines a code that takes long gives way to one that waits, and the turns
are shared between the accounts that asked before they are shared between one
account's codes, so an account with a thousand codes waiting holds another up as
long as one with a single code does (`turns.rs`). The node signs again when no
block can carry its signature any longer and none did. A node whose preparation
has not finished when
a quorum's has compiles the code in the block, which that quorum showed to end. An
engine whose configuration or wasmtime version differs names another folder and
compiles its own. Each open removes the folders of engines it does not run and
the modules of codes that no program runs or ran just before and no schedule
names. While the node runs, the preparing worker removes the modules of such a code
each time the programs program moves, so a node that stays up keeps what its
programs run, what they ran just before and what waits, however many changes
landed.

How deep a run may go is the count's to say, never the computer's: nodes whose
compilers lay out a function's frame differently must all end a run at the same
call. So the native stack has to hold whatever the count admits, and how much that
is depends on the compiler, so it is measured and not assumed. `frames.rs`
(`crates/kernel/runtime/src/`) reads each compiled function's frame from the check
the function opens with, on the two processors a node runs on. A run needs the
frames that its 65,536 units can pay for, at the worst rate its module has, and
the largest frame once more, since a frame stands before it is charged. A counted
run has 256 MiB. A module that needs more runs on an engine of the same settings
with as much as it needs, so its runs end where they do on every other node; that
costs addresses, and memory only once a run descends so far. The validators don't
sign such a code, so no account's code takes more of a node's memory than any
other. A function whose opening does not read, and a stack the system does not
give (`stacks.rs`), end the node: a run's verdict never says what one computer
lacked.

Every engine compiles with `native_unwind_info(false)`. A process keeps the
native unwind info of all its compiled functions in one table under one lock,
and taking a module out searches that table once per function, so with it on,
every load and drop of a module waits for every other. Traps and host panics do
not read it. A native backtrace stops at a program's frame.

With `DUCKTAPE_PERF_MAP=1` a node writes each function of every module it maps
or compiles to `/tmp/perf-<pid>.map` as `<code>::<function index>`, so `perf
report` names the program a sample ran in (`<code>~counted::<index>` for the
depth-counted engine, whose indices are those of the instrumented module).
Program builds strip function names, so an index is named against a build of
the same source that keeps them. A unit run with `PrivateTmp=yes` keeps the file
in its own `/tmp`.

`POST /v1/prove` answers a light client (`crates/kernel/light`): a borsh
`Prove { program, rows }` names one program and, for each row, its key,
the bytes its value starts with (else its latest write, which a delete ends) and
where to go on (`before`).
The settled root is a binary Merkle tree (`light::roots`, commonware `bmt`) over
every program's id, root and log size in program order, and a header opens only
`$network` and the asked program with a multi-proof: its reader learns no other
program's name, root or size, only how many programs the tree holds and, from
the opened leaves' positions, how many sort before each opened program.
The answer is the header of the newest close the node holds with the block that
settled it (an epoch's close with its opening block, or a later height a block
stamps), that block whole or, from `Version::Headed`, its heading, and, for
each row, the write the program's log held at that close with its op proof, or
`Absent`, `Unheld` (the node's log starts past it) or `Before(n)`: a page of
the log held no write of it, ask again with `before: n`. A row's latest write is
read where the log's index at that close names it, however much was written
since; only a value written over since is looked for page by page, from just
below the latest. A node refuses more rows than one listing holds `capacity`,
and one that has recorded no close since it started `not_yet`. A store keeps its log from the inactivity floor of
the close `load.proven_closes` closes before the newest (4 unless set), so a row a
program deleted that many closes before the newest still proves there: a light
client that reads a few closes late still finds a row its claim names. A node that
opens with closes recorded keeps each log whole until it has held that many
closes again, so a restart or a roll shortens no window.

`POST /v1/prove/changes` answers a reader that trusts an older validator set
than the node's newest close: a borsh `ProveChanges { program, after, limit }`
is answered `Changes { changes, next }`, each `Change { epoch, header }` a
`Header` as `/v1/prove` gives one, opening `$network` and the asked program,
for each change of the validator set the node saw, epoch ascending after
`after`, at most `limit` (and `capacity` listing) a page and no more than a
block's bytes past the first; `next` is the last epoch given while more remain.
The writer keeps them in history beside the first protocol proof, outside the
rolling window, at each epoch opening it records: the first opened close of a
set unlike the one kept before, with the `validators/<epoch>` proof built while
the `$network` log still holds it. A change whose opening more than a third of
the set before did not sign (`light::Trust::links`) is replaced by a later
opened close of the same set that such signers finalize. A full replacement is
kept unlinked: no signature bridges it, and none is made up. A reader accepts
the headers in order from its own trust (`Trust::accept`), so the node is
believed in nothing; one that cannot link still needs a new trust anchor.
A halo or node that slept through every one of its trusted validators being replaced
walks these pages so, from any member (`node_client::followed`). An older node answers the route 404.

A node writes the changes it saw open, so one started from a snapshot writes none before it. It takes those
from the members it links to (`history::gathering`): where what it keeps does not lead on from the network's
first validators, it asks each member once by `POST /v1/kept/changes`, a borsh `KeptAfter { after, limit }`
answered `KeptChanges { changes, next }`, paged as above, each `KeptChange` the change whole, whatever
program a header is later asked for. It keeps one only where `Trust::accept` takes it from the one before, so
a member is believed in nothing, and drops a kept one between the two that does not lead to it: a node that
joined on a new set keeps the first close it saw of it, which may be signed by too few of the set before. It
asks as it starts and again as it writes a change no kept one links to, all of them side by side, so one that
never answers holds up no other. An older member, which answers the route 404, is passed by, and a member is
asked again once its link ended and it is back, as after it was updated. So the way from the first validators to today's outlives the computers the network began on, as
long as one node that holds it is up beside the next. Nothing leads over a set replaced whole at once, and a
fork, whose set its owner named, takes none.

A light node is a workspace whose `halo-node.toml` or `node.toml` holds `[light]`: a trust anchor
(the network's `network` name, its `epoch_length`, an `epoch` and that epoch's
`validators` as hex keys) and `verify`, false unless set. It reads the network
through the one node it was given (`--node`, or a halo's member), and by default
it takes each row as that node tells it. With `verify = true` it checks every
write that node shows it against the roots the validators finalized, and refuses
one that does not check. That shows the network wrote it, and no more: that the
write is the row's last, and that a row the node calls absent is, stay that
node's word. Such a read waits for a block that settles a height at or past the
one it reads at, so it is slower. Either way it keeps its trust in the workspace's
`light.trust` and moves it on at each epoch close the node proves: a block that
more than a third of the set it trusts finalized. Where the newest close does not
link to that set, it goes on by the walk above.

`/v1/heads` is a WebSocket of the chain's finalized heads, for a client that
needs the chain's height and time without its blocks: one borsh `Head { height,
id, time }` for each block the node applies. It opens with the newest head the
node has applied since it started (none before its first block). Like
`/v1/changes`, it pings with the height at each epoch's last block and cuts a
client that stops draining it: at an epoch's last block, a socket the node is
still writing a block from before the previous epoch's last block to is cut. A
client that reads is never cut however late its pongs come. `node_client::Client`
reads each of these sockets on a task of its own, so a ping is answered whatever
the stream's caller awaits, and that task reads one message ahead of its caller:
past it what the node pushes waits in the socket, and a caller that reads none
for so long is cut by the same rule.

`ducktape shutdown`, SIGTERM and SIGINT stop `ducktape run` the same way.
The node stops taking blocks and lets the block it is applying finish. It
closes every `/v1/changes`, `/v1/watch` and `/v1/heads` socket, and every `/v1/session` that hears the heads, with a going-away close frame, flushes its
state to disk and exits 0, so the next start replays no write log. A signal
that arrives while the node is still opening its state ends the start at
once.

## How it is built

| Layer | Where | What |
| --- | --- | --- |
| Kernel | `crates/kernel/` | `abi` (the bytes ABI, the signed frame as a client writes it, and which of its languages a speaker uses to a reader), `chain-frame` (signing and checking a frame, a block's layout, and what a finalized block is), `clock` (the clock deadlines are kept on, and the one dates are read from), `program` (the small program SDK the fixtures compile against), `runtime` (the wasmtime embedding), `state-proof` (the bytes state is committed in, and the checks of a proof against them), `state` (the authenticated store and its commitments), `stored` (how a node or a halo writes a record it keeps on its own disk, so every later release reads it), `host` (the sandbox: submit, query, and the messages a frame emits, run in that frame; its `query` module serves every host call a query makes, over the kernel's own rows or the proven ones a halo reads), `node` (frames, blocks, the mempool), `consensus` (Simplex BFT over marshal, a proposed block as the list of its frames, per-epoch engines, catch-up), `statesync` (a joiner adopts a network's state); `fixtures/` is its own workspace of wasm32 test programs, which `fixture-wasm` compiles from source whenever the test suites build, packing the interface a fixture declares as its `ducktape.schema` section, and whose `home()` is the folder a test's node opens in, with what earlier tests' nodes compiled of them |
| Programs | the `programs` repository | The contracts a program compiles against (`crates/kernel/abi` here, which it takes by git at the core rev it pins, and the full program SDK, programs `crates/sdk/program`), the system programs (programs `crates/system/`: the boot set, `programs`, `valset`, `identity`, `blobs`, `awaits` and `halo`, whose suite founds this host over their bytes, and `scheduler`, `access`, `ownership` and `crosspond`) and the app programs |
| Disk | `crates/disk/` | `disk`: how much room the disk has, and what a failed read says of the disk, for every store a node keeps: a database's errors, and the rows it lays again once damaged (feature `table`), and the errors of the logs under the commitments and the marshal (feature `logs`). It also reads a file's bytes into memory its own thread touched first (`read_at`) |
| Memory | `crates/memory/` | `memory`: what a process has in memory, what more it can take below the limits of its cgroups and on its computer, and what a cgroup holds, for the connections, a halo that says it and the runs it measures |
| Inbox | `crates/inbox/` | `inbox`: how one task asks another that reads its asks from an inbox. Every word the inbox took is read or let go of, also one on its way as the task ends, so whoever asked hears the answer or that none comes. tokio's own `mpsc` can keep such a word for nobody, its reply with it |
| Blobs | `crates/blob/` | `blob`: the framing a blob's id hashes and the blobs program's contract (wasm32, no features); the content-addressed store (feature `store`), of which a process has one for each directory: an open answers the one still open there, a hold keeps it open, and one still closing on another thread is waited for; and the service a node gathers, serves and receipts blobs with over halo (feature `node`) |
| Readers | `crates/borsh-json/`, `crates/program-client/`, `crates/ducklink/`, `crates/gitcore/` | What anything outside a program reads one by: `borsh-json`, a program's ops, queries and replies as JSON by the schema its code carries; `program-client`, which reads what a live program's code says of itself from a node and speaks to it that way, so core links no program's crate, a computer's own words to its network among them (`computer.rs`), and which states once each op and query that a command, a node or a halo asks by name, with what is read of the answer (`asks.rs`, and `forge.rs` for what git's helper says to forge); `ducklink`, the one grammar of `duck://`; `gitcore`, git's objects, packs, walks and merges |
| Network | `crates/networking/` | `halo`, the network between members off consensus: QUIC on UDP at each member's registered halo address, admission of current members by node key, lanes bound by name over the halo role's table, the egress pacer and its priority classes; `live-wire`, the messages a desktop client and a node speak to publish and subscribe to live tracks, which a client links on its own; `connections`, what every connection to the computer has it hold, and which is let go once that is more than it has left (its HTTP side is the feature `http`); `seating`, whom halo seats, read from the chain through a client; `routes`, the address this computer's packets leave from and each time that changes; `router-port`, the port a node asks its router for, renews and gives back; `stated-delivery`, a message on the mesh whose sender is told its fate ([docs/mesh-frames.md](mesh-frames.md)) |
| Wire | `crates/node-wire/` | Every route and message of `/v1` once, over `abi`, borsh and serde alone, so the node, its clients (`crates/node-client/`) and the app, in a browser too, link one copy; its tests hold the bytes |
| Daemon | `crates/noded/`, `bin/node/` | The `/v1` HTTP and WebSocket surface, the lookup mesh, the workspace on disk, the client, and the `ducktape` binary |

A part that need not know of another does not link it, so a change to the other never reaches it:

- git and every client read the chain through `node-client`, which links neither halo nor QUIC. What
  halos need to seat each other is `seating`, linked by halos and nodes alone.
- `consensus` orders frames and decides blocks without the kernel that runs them. It names a block by
  `chain-frame`, and gives a reader the finalized blocks it asks for rather than its engine's mailbox.
- `statesync` is told what a finalized block is by `chain-frame` as well, and links no consensus.
- The protocol of stated delivery links none of the commonware network that carries it.

`bin/node/tests/boundaries.rs` holds the crates each of these may not reach.

### Halo lane traffic

`Plane::traffic(after, limit)` reads cumulative payload counters and a peer/lane
page sorted by `TrafficKey` (lane name, then peer key). The exclusive `next` key
continues the page; a zero limit returns only the total, with no continuation.
Rows and totals last for the Plane lifetime, including after a lane is unbound
or its table changes. Each call observes current counters, not a frozen snapshot
across pages. Compare observations from the same Plane lifetime to derive rates;
there is no earlier history in this API.

Bytes count successful stream reads/writes and datagram payloads, excluding lane
hellos, metadata, QUIC framing and retransmissions. Blob payload belongs to its
Halo lane and must not be added to the Halo total again. Datagram sends mean the
transport accepted them, not proof of remote delivery. Received datagrams count
before the lane queue, whose discarded datagrams are counted separately. Open
failures count local outgoing attempts; read/write failures count failed payload
I/O polls. Active streams are metered handles: dropping one or taking its
`into_inner()` ends accounting, not necessarily its underlying connection.
Connection health and validator signed-height lag are separate observations.


### Stowed blobs

A network may keep the bodies no block reads in storages, places of its choosing, so a validator's
disk holds little more than the state. Whether a block reads a blob is its holder's to say, once and for
good for each kind it holds (`HostOp::BlobUnread`, a row under `unread/` in `$blobs`): a program's code
or a git object is read by blocks, a file's chunk is not.

Saying so changes nothing until the validators' vote lists a storage, which writes the blobs program's
`stowing` row. From then on, at `Version::Stowed`, a hold of such a kind is written into the blob's
roster as `Held::Unread`, with the kind, the length and the block its custody began (`since`): the
same bytes let go of by all and held again are another custody. That is the only thing the chain
writes of it: which storage has which body, and which node let go of it, are never on chain. A blob
every holder's entry says it of is refused to blocks (`wrong_state`) on every node alike, whether
that node still has the body, `BlobStat` answers from the roster, and a query or a `$reads` reads it
as before. A program that holds one without putting its bytes gets such an entry whatever it said,
since the body may be gone from every member; one that puts the bytes has them in that block, and
blocks read them again. When the last program lets go of one that an upload still names, the entry
left is the blobs program's own (`Held::Uploaded`), until that upload's custody ends.

No block needs such a body, not even one a node replays after the network let go of the body for good.
A hold takes the kind and the length from the upload's custody, which a quorum of the validators
checked against the body before they receipted it. One that another program holds and that is not
stowed gets a plain entry, and waits for the pass below.

A program that reads such a body in a block would lose it at the first listing. So from
`Version::Stowed` on the kernel keeps, under `reader/` in `$blobs`, the code of each program whose
block read one every holder says no block reads. `HostOp::BlobReaders` names those that still run that
code, and the blobs program refuses the first listing while there is any. A program is updated to read
outside a block, or removed, and is named no more. One that read none since that version is not known.

What was held before the first storage is stowed in pages of at most `blob::contract::storage::PAGE`
blobs (`Op::Stow`). Each validator's node finds the next page itself: the blobs of a kind their holder
says no block reads, with the kind and the length it read in each body. It says the page, of which the
blobs program keeps the id under `said/`, and once a quorum said the same one the page is stowed
(`HostOp::BlobStow`) with no body read. A node that hears another page than its own looks again, and
says one page once. A blob whose body no member has is left out and stays as it was. Such a pass covers
the kinds said before it began, whose number its pages carry, and a kind said since has the validators
begin another.

The rest is each node's own, outside consensus. A block tells the node's rows (`blob::stows`) what the
rosters it wrote say. A worker (`blob/src/service/stowing.rs`) asks each listed storage to have every
such body, tells it which custodies are over, lets go of a body once as many listed storages as the
voted `copies` said they have it (0, the default, for never), and brings back the ones it is to have
again: where `copies` rose or a block may read one. It works when a block changed a roster, the list, the
copies or how a storage does. At the first ask a storage does not answer it rests, and asks again as
the node hears its network go on, block after block, until the storage answers: one that was unplugged or lost its
disk takes what waited though nothing new is written. It brings bodies back a page of
`BROUGHT_AT_ONCE` after another, and rests at a page with one that a storage or a member did not answer
for; the next time it goes on after that page, and from the first body again past the last. So while a
storage is away each block asks for one page, however many bodies wait, and none waits behind the same
few. A block it was not told of, as after a crash or a state sync, has it walk the state's rosters and weigh every
row once more. `HostOp::BlobStowage` answers a query how the node it is asked of is with them, and
is refused to a block: a body counts as `here` only once it is on that node's disk, and one still to
come back as `gone`, so a storage is safe to take out once nothing is gone. A node receipts a bundle naming a body it let go of as one it has.

What a storage is, and what it answers, is `blob::contract::storage`: a listed `Storage` (its name,
the label written in its own place, the program that runs it, its halo node and lane), how it does
(`Standing`), and `Ask` and `Answer` on its lane. A storage takes and deletes by the chain's own word, at
the block the asker saw or later, so whoever asks changes nothing it should not. A row, an ask and an
answer may each gain a field at its end (`docs/growing-shapes.md`), and a reason is `REASON` bytes at
most: the blobs program refuses a longer one. The kernel and the node know no kind of storage. A node
that serves a body it has not (`/v1/blob`, `/v1/blobs` and its siblings, a member's sync), or runs a
query or a `$reads` that reads one, asks the listed storages in turn (`noded::placing`), the one that gave a body
last first, and the next one also once two blocks went by with no answer, so a storage that hangs keeps
nobody from a body another has. It then asks the members
unless it let go of it itself, checks the bytes against the id, and keeps no copy; the query runs again
over the body it was lent. A body nothing gives is refused `wrong_state`, naming each storage and why
it did not give it. A member asked by another for a body it has not asks the storages by its own state
and passes the body on, since the one that asks may stand at a block before the network had storages.

### The blocks a node keeps

What a program needs stands in the state, so an old block serves only whoever replays from before it
or asks what stood in it. How many its node keeps is its owner's to say, with no vote, because no node
needs another's old blocks to follow: `keep_blocks_days` is a number of days or `"all"`, and a week where
nothing is set. Days are counted in blocks at the network's block time. Whatever is set, a node keeps
what it goes on from itself: the blocks of `proven_closes` and two more epochs.

The finalized blocks and their certificates are two archives, and an archive of commonware lets go of
nothing but the whole of itself. So a node that does not keep every block lays both in stretches of
65,536 heights, each an archive of its own (`crates/kernel/consensus/src/marshal/stretches.rs`). As its
tip passes each 1,024th block it looks from which height on it keeps them
(`crates/noded/src/old_blocks.rs`), and the oldest stretch that lies below that whole goes
(`blocks_let_go`). Its files are removed beside the marshal, which waits for none of them: the first
archive holds a month of blocks or more, and a network of one validator would stand still as long. One
goes a look, once the one before it is gone, and a stretch takes 64 looks to fill, so none pile up
however long an epoch is. The archive from before stretches takes no more heights once one has begun, and
goes as the oldest of them. A stretch stays listed until its files are gone, so one whose removal a stop
cut off opens again and goes at the next look.

A node whose owner set nothing also gives way to its disk: the blocks it keeps for others are never to
outweigh the room the disk has left. While they do, it lets go of all but what it goes on from itself,
one stretch a look. A node told a number of days, or to keep them all, keeps to that however short the
disk is, since its owner counts on those blocks.

No block goes in the first month. Each store counts it for itself, by no clock and no vote: a core that
reads stretches names its build in the state store, beside the height at which the first of such cores
had caught up with its network, having heard a quorum of the validators sign the block it was at
(`StretchReader`, `crates/kernel/state/src/storage.rs`), and the first stretch begins 30 days of blocks
after it. So a computer that was off for longer than that has all of its month before it as it comes
back, while one that is off for a part of the month has that much less of it. The archive from before the
first stretch goes once the days kept lie above it, a week later where nothing is set. That month is there for three things. A computer may go back to a core that looks for
every block in the one archive. The other members come to a core that takes the state where a block is
gone, before any is. And an owner who wants to keep more has time to say so. Where a core from before
stretches runs meanwhile, the month begins again after it. A build that names no commit begins no stretch,
and neither does a node set to `"all"`.

A core from before stretches would find neither the block its state is at nor the certificate over it,
and a validator alone in its network would then wait for that block for ever. So before the first block
goes into a stretch, the node closes its state store to such cores, as it does before its first pack: it
writes the height in a layout they don't read (`OpenTo`). One that is started all the same ends with the
store as it was, and where a vote brought it, the computer returns to the core that worked. A state taken
anew is open to them again until its next block closes it.

A node says from which height on it holds every block through its tip, in the `ducktape-blocks-from`
header of `/v1/status`. It is not the lowest block it holds: a node that took a state anew skipped the
blocks before it, and a follower sent below that gap would wait there for ever.

**A node that was away longer than the others keep blocks takes the state, and one that was not replays.**
It hears an epoch two or more past the one it is in, which a node that follows never does, and asks
every member it knows whether it holds the block after its tip (`crates/noded/src/behind.rs`). Links
open one by one after a start, so it decides nothing before each has answered or can't be reached.
Where one holds the block, the marshal fetches it as ever. Where at least one that is past the block
has let it go and none holds it, it will never come, and the node takes the network's newest state over
its own as it does for a blob nobody gives (`state_readopted`, reason `block_unheld`; "Use a network").
It checks first that the epochs lead from what it trusts to that state, and keeps its own where they
don't (`state_untrusted`). A member on a core that sends no such header says nothing either way, so
among such members alone the node waits. Each newer epoch it hears has it ask again. The blocks it held
stay for as long as its owner set.

By then the network may run a version this core does not execute, whose state would be of no use to it.
So before the node lets go of its own, a member holds a head past it (`statesync::ahead`), which is the
one it takes, and it learns the version of the block after that head. A version adopted in an epoch begins
past the first block of the next, so the last close of an epoch before the head names it: the node's own
state tells it where the node is past that close, and the validators' records prove it from there on
(`Proving::runs_now`) where it is not. Where they prove a later one, begun or adopted alone, the node keeps
its state, takes the core they name (`leaves_for_the_core_of`), and leaves for it as one does whose next
height waits for a core. That core opens the state as it was left and takes the network's. Where the
workspace follows no core the node ends `failed` (`Unfollowed`), and where nothing past it is held or
proven it stands where it is (`state_kept`) and asks again. A state taken for a blob nobody gives goes the same way.

### Blob transfer outcomes

`Service::transfers()` reads cumulative fetching and serving outcomes for that
service lifetime. Fetching counts owned peer-transfer attempts, not callers that
join the same pull, cache hits, or the retrying high-level fetch operation.
Serving counts accepted requests through their worker's answer completion.
Both report started, in-flight, completed, unserved, failed, superseded and
cancelled attempts. Protocol `Lacks` replies (including an offset past the end)
and the refusal of a member that binds no blobs lane are unserved; transport,
storage and validation failures are failed. A higher
priority pull superseding another attempt is not a success or a failure. Dropping
a joining caller does not cancel the worker it joined; only an unfinished
attempt actually dropped is cancelled. Reads are current, non-atomic cumulative
observations, not retained history. Transfer throughput comes from Halo's blob
lane, not an additional byte total here.

### HTTP request traffic

`Daemon::http_traffic()` reads cumulative HTTP request-lifetime counts for that
node instance. Requests remain in flight until their response body ends, fails
or is dropped; returning headers alone does not complete a streaming response.
Empty bodies and responses whose method/status forbids a body complete at
headers; this includes HEAD, successful CONNECT and informational/204/304
responses. Upgrades complete the HTTP handshake, not the upgraded connection. Client/server error counts describe response-head
status classes; body errors and unfinished cancellation are separate terminal
outcomes. Completed means body completion, not a successful status. The outer
HTTP middleware also observes CORS answers and extractor rejections. Snapshots
are current non-atomic observations, not retained history or physical wire
bytes. Existing slow-request logging still measures time to response headers.

## Develop

```sh
cargo test -p host -p node -p consensus -p statesync -p noded   # the kernel and the daemon
make test                                                       # everything the repo verifies locally
```

`.forge/workflows/gates.toml` runs once in forge's merge line on the squash commit
a change lands, which is the commit `main` then holds, and never on a push; a job gates the
merge when core's required statuses (forge `status_required`) name it. `ops` fails a file that
names one network's address or machine or a privileged command, refuses a crate fetched
from a ducktape network, checks that `Cargo.lock` resolves under `--locked` and that every crate states its
license, holds the workspace to rustfmt and
`vendor/Cargo.lock` to the versions the root lock ships (`make format-check`), and parses the
shell scripts under `ops/` and runs the tests beside them (`make ops-test`), and asks tools' `known-holes.py`
whether a library the squash adds to a lock has a known hole that `deny.toml` gives no reason for
(`--since HEAD^`, tools `docs/known-holes.md`): each takes seconds, so they are one
job, which asks for one place. And
`tests` runs every test of the workspace on a compute slot labelled `udp`, whose sandbox gives a
run UDP and Unix sockets of its own, and `merge`: every change behind a landing waits for its
slowest job, and compute hands a run to the machine holding the fewest, however fast that machine is,
so a network rules `merge` on the slots of its fastest machines alone. It builds through `target-used cargo` and ends with
`target-used sweep`, so the job's cache line keeps only the units that build used, each with the
incremental session its next build takes up.
Its test programs have their `fsync` and `fdatasync` answered at once by `ops/unsynced.c`: a disk may
confirm fewer than a hundred writes a second, the stores the tests open wait for thousands, and every file
they write is deleted with the run. cargo and rustc, which write the cache line, wait for the disk as ever,
and so does a test you run yourself. Each program runs as soon as it is built, eight at once beside the
build (`ops/beside.py`), but for one that passed before with all it looks at as it is now, which could only
pass again (`ops/looks.c`). Each one's words come out whole but for a test that goes on for long, which is named while
it does. So a test shares its machine with other programs' tests as well as with its own program's. The own
tests of the crates patched in `vendor/` follow in the same job where a landing itself touches one, those of the
crates it touches and of every one built on them (`ops/vendored.py`): what a change tested ahead of it did to
them, that one's own run answers for.
`.forge/workflows/lint.toml` runs on each change opened or given a new head, where its author sees a
red, and on each push to `main`. What it says on the head stands for the squash, passed or failed (`stands`,
programs' `crates/app/forge-ci/README.md`): the merge line waits for a run that still goes, and runs the file
itself only where the head's run said nothing. Its `macos` runs
clippy with `-D warnings` over what the macOS release builds (`node-bin` and `halo-bin`, with
every workspace crate under them) on the compute slot labelled `mac-check`, the one place their
macOS-only code compiles: a cross build from Linux has no macOS SDK for their dependencies' C.
`.forge/workflows/compile.toml` asks for the format and about the libraries added to a lock too, and checks that
every target of every workspace crate
compiles and passes clippy, tests
included, on each change opened or given a new head and on each push to `main`, whose run writes the
cache line the heads read. The merge line does not require it: `ops` and `tests` ask for the same there.
A check leaves only pass or fail, so `ops` and the job of `compile.toml` ask for a slot
labelled `check`. A network that hosts this repository rules that label on the terms of the compute slots that take
its checks (halo `terms`), or they wait in compute's queue; a slot kept `reserved` because its machine may
build nothing that ships takes them through it. The release's Linux jobs ask for `after-landing`:
every change in line waits for the `merge` machines, so a network rules that label on the slots of other
machines, which may build what ships (one of them labelled `udp` too, which `founds` needs), and no release cut
from `main` holds up the next landing.
The host's depth test runs the full nesting cap on Tokio's fallback stack in debug
and on half of that stack in release.

[`AGENTS.md`](../AGENTS.md) holds the rules that bind changes to this tree.

## Documentation

[`docs/README.md`](README.md) is the index: one line per document,
grouped by the question it answers; [`ops/README.md`](../ops/README.md) covers
the operator scripts. Nothing else documents this tree: the code and its comments are the
record.

### What a node tells by name

`crates/node-wire/src/tells.rs` holds each fact a node tells its readers as a name, an ask and an
answer: who is in the network and how far each is (`network`), the blocks it was slow to apply
(`slow_blocks`), what it stores (`storage`), what it carried (`traffic`), the apps, blobs and core its
release channel offers (`catalog`, `pack`, `core`) and where that core comes from (`core_source`).
`POST /v1/tells/<name>` takes the borsh ask, empty where there is nothing to ask, and answers the
borsh answer. Both are read as a value with nothing after it (`docs/growing-shapes.md`), so each may
gain fields at its end. A name the node does not tell answers 404, and a node that tells by name
names `tells` in `/v1/capabilities`.

An app carries such an ask for a view that came from the network, reading neither the ask nor the
answer. So whatever stands there tells every reader alike, and asks nothing of the node but the
answer: `core` takes no binaries, as `/v1/core` does, and nothing there is the owner's alone. Nor does
anything there tell what is in a program's state, as `storage` tells only how much each keeps: the view
says it reads the chain and the node, and says apart that it asks programs. Who may read each is judged
as for the route that tells the same (`/v1/network`, `/v1/catalog`, `/v1/pack`, `/v1/core`,
`/v1/core/source`, `/v1/traffic`, `/v1/storage`), and `slow_blocks` as `/v1/health`, whose slow blocks
it tells a page at a time. `wire::tells::route` gives a name's route, and none for a word
that could lead anywhere else.

### Current traffic observations

`POST /v1/traffic` takes `wire::traffic::Ask` and returns its `Page`, Borsh in
and out like the other typed node reads: what this node itself carried. Halos send
egress, not the node, so the page's `egress` is always empty and measures nothing;
it stays in the shape because published apps and views read it. `halo_limit` and
`peer_limit` independently bound lane/peer and member-connectivity pages. Each has its own exclusive cursor; zero returns that collection's totals
with no rows or continuation, so paging one need not resend the others. A page holds
at most `noded::wire::MOST_LISTED` rows whatever its limit asks. A lane/peer row lasts
while the node links the peer or may dial it: a key no member goes with its last link,
its counts kept in the total, and starts from zero when it links again. Malformed bodies or an
invalid Halo cursor key are refused through the ordinary typed HTTP refusal.
The additive route does not change the existing node contract or network reply.

Observations carry the node key, node start time/height, observation time and
current tip height. Compare cumulative readings only from the same node/start
identity. Pages observe current non-atomic counters, not one frozen snapshot
across subsequent requests. Bytes have the application-payload meanings above;
Blob throughput overlaps Halo, not another additive total. HTTP request counts
include requests to this route itself. Status classes, body outcomes and active
lifetimes stay separate; the API does not manufacture rates from one reading.

The member page retains the existing `PeerStatus` signed-height observation and
reports authenticated Halo paths independently. A valid remote key with no paths
has no observed Halo connection; uninterpretable key bytes give unknown paths,
not disconnected. The explicit local marker distinguishes this node from a
remote peer without a link. A signed height is not connectivity or a checked
vote signature; it has the same meaning as `/v1/network`. Reads do not start a
background sampler.

### Current storage observations

`POST /v1/storage` takes `wire::storage::Ask` and returns its `Page`, Borsh in
and out. Physical figures come from the filesystem: `disk` is the statvfs of the
filesystem holding the workspace (total, free and available to the node's user;
unknown where the platform has no statvfs), and each of the store's own
directories in the workspace (`activity`, `blobs`, `history`, `runtime`,
`snapshots`, `state`) that exists carries the bytes its tree allocates on disk. Nothing else
in the workspace is named, since the answer is unsigned and public. Those bytes are counted file by
file for each answer, a third of a second of a processor on a node with six million blocks, so a
reader counts them once and asks again with `without_workspace`, which counts none. The blob log reports its own accounting: segments and their file lengths,
live and dead record bytes (dead bytes wait for a tidy round) and the framed
files a large blob takes.

Logical state is counted per state namespace from the confirmed view, keys and
the key and value bytes the namespace serves, with the programs whose place it
is; reserved host namespaces carry no program. `namespace_limit` bounds the
page, at most `MOST_LISTED` rows, and `namespace_after` is its exclusive cursor; zero returns the namespace
total with no rows. The state store keeps each namespace's totals in one row of
its own, moved by the write that moves the keys, and one row says the height
they all stand at, so a page reads one row for each namespace on it however much
the namespace holds. A store that opens with totals at another height, as after
blocks an older release applied, drops them and counts nothing: neither a start nor
a block ever waits for a count. The first ask for a namespace with no totals counts
it from a snapshot, beside the blocks, one namespace at a time; what blocks move
meanwhile is added as it ends, so that answer is what the newest block leaves, and
the row stands from then on. An ask given up goes on counting. A join and a state taken over move
the totals with the keys they write; a count one of them cuts answers what it read and leaves no
row, and a namespace that had none has none after it. For the totals a block's commit reads once
what each key it changes held, and by the same reading it leaves out each deletion of a row the
store does not hold, so a row that came and went inside the block is written nowhere. Its roots are
the same either way, since no op log takes in such a deletion. The block's own writes still name the
row, for the node and whoever follows `/v1/changes`. Framed files count only
when they hold a blob the store holds, never a write in flight. The reply holds
one observation with its time and tip height. The node keeps no storage history:
growth needs two observations, and a reader that has none earlier has no growth
to show.

## License

[Apache-2.0](../LICENSE). Each crate under `vendor/` keeps its own license, beside it.
