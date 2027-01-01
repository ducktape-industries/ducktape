# Repository Instructions

## Where to look

`docs/README.md` is the one index: one line per document, grouped by the
question it answers. Load the document that answers the question, never the
tree. It covers the repository README, `docs/reference.md`, this file and the
per-area README under `ops/`.

## Live contracts and execution history

- Keep the execution rules needed to replay committed blocks. A change that
  alters execution results for the same state and block needs a protocol version.
  The validators' role records when that version begins. Network names, ancestry,
  local install dates and node contracts never select rules. Never sign or execute
  a block under an unknown protocol. This decision applies to block execution only
  (orthory, protocol spec 1797364268 comment 48).
- A version belongs to one change and is closed once that change is on main,
  because a new network starts on the newest one with no vote. The change appends
  its variant to `abi::version::Version`, whose place there is its number, and
  every gate names that variant. Two changes that append at once conflict, and
  the one merged second takes the next number.
- A new version is made only where one of the reasons that let a change into core
  (below) needs a block to execute otherwise: execution gets faster, a security
  hole closes, or a fault somebody meets today is repaired (orthory, engineering
  17984 and 21813). Each one is a vote no network can take back, and a
  program that needs it runs on no network that has not voted it. The change's body
  names the reason on a line that starts `Why the version:`, with the link of the
  measurement, the hole or the report, or of orthory's or eddy's own decision to
  have that version, and the reviewer refuses an appended variant without it.
  Anything else is built so that a block executes as it did: in a program, or in
  what nodes say to each other.
- No version needs an app's update. A person may keep an app of their own under
  any name, so a network that had to update an app before a version could begin
  would never take the core that brings it. Every program that ran below a
  version goes on above it as it was; what a newer program adds on top waits for
  the version, never the other way round.
- A tag a frame or a program can ask the kernel with (a signature scheme, a
  `HostOp`, a `$reads` or `$carrier` act, anything inside them) names the
  version it began at in `abi::began::LATER`. A block below that version reads
  the tag as a build that never knew it does. Where a core that a network was
  given reads a tag at some version, its row names that version or an earlier one:
  a computer joins with the stable of that day, so two builds run one network at
  one version, and a later row would split it. Here and in what follows, the cores
  a network was given are every published stable and every `next` build that the
  network publishing them voted for (§ What May Enter Core). The wasm imports
  `host_call`, `host_take` and `host_park` are the whole set, so a new host
  function is a `HostOp`; another import would load on some builds only.
- A form (a stored record, a message, an ask, a route) is deleted only when no
  core a network was given leaves it on a disk as it runs, sends it or asks for it, and no
  program of a published pack does. A node on a person's computer moves as its
  network votes, or to the newest stable where it failed and its person starts it
  again, while that network keeps the programs it was founded with until somebody
  there updates them, so nobody can be told an order between the two. The first
  release a network could be founded with is 2a6d0b13 (29 October 2026): a form that
  ended before it may go. The process asks without an env and the empty egress part of
  `/v1/traffic` stay for this reason.
- Extend live wire contracts. Do not add speculative compatibility paths or
  a version gate for connections or admission. The
  invitation/join flow in particular is v1 — a "v2" hint anywhere in it is a
  bug. The node contract number (`noded::NODE_CONTRACT`) gates nothing: no
  client, join, sync source, halo link or lane refuses on it, and status
  reports it as information only (orthory, duckpond #engineering 8525, 8530,
  8928). That holds only because the messages every client reads
  (`/v1/status`, the frame it signs, the receipt) keep their layout across
  contracts: a new shape goes on a new route, which an older node answers 404,
  or behind a capability the node advertises, never into one of those. halo's
  control messages and the lanes' messages are append-only the same way: a new
  message is a new variant at the end, an existing one keeps its layout, and a
  reader skips a message it does not decode. `docs/growing-shapes.md` has the one
  form every shape takes that a reader built earlier must still read. A node waits on
  no client: that our own apps are published first is our release's order
  (ops/node-roll/README.md), never a check in the node.
- No core change needs a program's Set, a vote or another node's update to keep
  what works today working (one did, before publication:
  `ops/node-roll/README.md`, step 3). A network's computers come to a newer core
  one at a time, on networks nobody can tell an order to. What is new between nodes,
  or asked of a program, falls back to what the older side answers: offer the new
  form, and take its refusal for the answer of an older build
  (`noded::live::lane::after`). A network's programs may stay older than its nodes for
  good, so a node asks a role only what every program that fills it answers, and where
  the role refuses an act that began later, it goes on as it did before that act was
  there. A voted version says what the kernel carries, never what the network's program
  knows. A rule that must close on an older computer is
  the program's to switch, by what it writes on the chain, and never waits for
  every node. A change to what crosses the wire is held by a test whose peer is
  the older build (`live/tests/older.rs`).
- Which binary runs a workspace is the workspace's own network's to say: the core its vote
  adopted (`node_home::adopted`), which `run`, `start`, a service, a container and `halo` all
  become by themselves. Nothing else, no app, starter or installer, replaces, picks or pins it.
  A coordinator is of no network: it runs the file its operator starts, or, at the time of day they
  set, its publisher's later release (`halo-node`'s `renewing.rs`).
- What an earlier core a network was given left on a disk opens in every later one, on networks
  nobody here founded or can name. A release that needs something new of a ledger makes it
  itself at start, from what the ledger holds, and a test opens a ledger the earlier
  release wrote (`statesync/tests/older.rs`). A borsh record a node or a halo keeps
  implements `stored::Stored` (`crates/kernel/stored`), has a type of its own rather
  than a wire message's, and a change to its shape raises its `LAYOUT` and reads the
  earlier ones in `older`. The committed bytes of an earlier layout or ledger are never
  written again. `docs/reference.md` lists the records, and the files and rows
  outside this and why.
- A core keeps a workspace openable by the core before it until a protocol version that
  one does not execute begins, or, where none does, until the network votes the core
  after it: a core that does not work goes back to the one before
  (`node_home::adopted::moves`), which has to open what is on the disk. So a new
  `LAYOUT`, store or index is written from that block on or beside the old one,
  never in its place at open. The state store needs no version for that: a row names the
  last core that did its work there, and a new form begins once a core has done its own
  after another one that reads the form (packs, `crates/kernel/state/src/storage.rs`).
  It may begin with no second core too, a month of blocks after a core which reads it had
  caught up with its network, where only such cores worked there since (stretches,
  `crates/noded/src/old_blocks.rs`): a going back comes
  within days, and a second core for each new form is what networks tire of. Either way
  the store closes itself to the cores before it as the form begins (`OpenTo`).
  `crates/kernel/stored/src/tests.rs` fails on a record whose `LAYOUT` was raised without
  that.
- Every route and message of `/v1` is written once, in `crates/node-wire`, over
  `abi`, borsh and serde alone so a browser app links it. A client that reads a node
  depends on that crate; it never writes a layout of its own, which compiles
  while it is wrong and fails on a person's device.
- A number versions one contract between two sides, and no shape belongs to two
  contracts. What an app and a node say while founding is `node_wire::setup`,
  whose LEVEL moves only when a founding must show an app something an earlier
  app cannot read; what a node and a pack say is `abi::founding`, whose LEVEL no
  app is ever asked for. The node turns one into the other field by field
  (`noded`'s `founder/shown.rs`), so a field a pack gains does not compile until
  someone says what an app is shown. Installed apps cannot be moved, so nothing a
  pack needs may ask them to be.
- A setting one build accepts is not refused by another, earlier or later. A
  computer moves to its network's core under a `node.toml` and a command line with
  nobody there to mend them, and the file it is started as stays older than that
  core. `Settings::parse` in `node-home` reads the keys it has and hands back the
  names of the rest, which `ducktape run` and `halo` write in their log. A value a
  key took is taken by every later build, and a run flag stays.
  `crates/node-home/src/config/taken.toml` holds every key and the flag beside it; a
  line is added there with its key and never taken out, and the tests of `node-home`
  and `bin/node` read it. The values are held where they are judged: the tests of
  `consensus`'s `cadence.rs` hold every timeout such a core took.
- Other versioning, upgrade gating, or migration machinery still needs an
  explicit user decision, never a side effect of a task.

## What May Enter Core (every network votes on each one)

- A network takes a new core by a vote of its validators, and each of its computers starts
  again for it, on networks nobody here runs. So what a node, a halo or a command of this
  repository does changes for one of three reasons alone: a security hole closes, a fault
  somebody meets today is repaired, or it gets really faster (orthory, engineering 17984 and
  22734). The change's body names the reason on a line that starts `Why core:` (one that
  appends a version says it on `Why the version:` instead), with the link of the hole, the
  report or the measurement, or of orthory's or eddy's own decision to have that change in
  core, and the reviewer refuses one without it, or whose purpose a program, a view or the
  app can meet with what core has.
- What people of those networks, or a script of theirs, have to do otherwise because of a change
  stops them halfway unless it reaches them with the core, and only its author knows it. So the
  body of every change says it on a line that starts `By hand:`, one line a step: who does it and
  when, what stops without it, and the command or op as it is typed. `By hand: none` says that
  there is nothing. A release carries the lines to every network and doesn't go out while a change
  says nothing (`ops/README.md` § A ducktape release), so each is written for somebody who knows
  nothing of the change. First see whether the old way can go on working beside the new one. The
  reviewer refuses a change without the line, or whose diff asks for a step the line does not name.
- A feature that needs a new core means that a boundary is wrong: say what is missing and
  ask before any code.
- Tests, documents, gates and the release's own tools land as anything else does, and no core
  is built for them.
- A core goes to the network that publishes it first, by a `next` dispatch, and to other
  networks by a `stable` one once it runs there: because it closes a hole or repairs a fault
  of theirs, or because it is called finished. No version begins on any network before the
  core that executes it is stable (`ops/README.md` § A ducktape release).

## No Embedded Wasm (the binary is not the program set)

- A ducktape binary NEVER carries a wasm artifact in its bytes. No
  `include_bytes!` or `include_str!` of a program, in any binary or library
  crate that a binary links — not behind a feature, not behind an env var,
  not for "just this one".
- The node is one artifact and a program is another. A program ships, pins
  and swaps independently of the binary that runs it: `ducktape init` reads
  every program the founding file names into the genesis block, a joiner
  receives the bytes as blobs over state sync, and a network swaps a program
  at a block through the program bound to the programs role. Bytes compiled
  into a binary are a second copy of a program that only a rebuild can change, and a rebuild
  changing what a node founds or joins with is a silent network change.
- Tests take a fixture program's bytes from `fixture-wasm`
  (`crates/kernel/fixture-wasm`), a dev-dependency only: its build script
  compiles the `crates/kernel/fixtures/` workspace for wasm32 whenever a suite
  that loads a fixture builds, then runs that workspace's `fixture-pack`,
  which packs the interface a fixture declares (its `interface()`, built
  with `program::schema`) as its `ducktape.schema` section the way a
  founding packs a program's; its constants include those fresh files. No
  `.wasm` is committed, and no test includes a checked-in blob.
- A test opens a node of fixtures in the folder `fixture_wasm::home()` gives. It
  starts with the images earlier tests' nodes compiled and gives back what its
  own node had to compile, so a suite compiles each fixture about once; in an
  empty `tempfile::tempdir()` every test compiles all of them. An empty one is
  for a test of the images or of compiling itself.

## No Invented Restrictions (an invented limit is an invented cap)

- An operation is refused only for a reason the user asked for or that
  correctness forces: a signature that does not verify, a key or account that
  does not exist, acting for an account the signer does not control, or an
  account that is suspended or revoked.
- Never limit an operation to one kind of account (a user's, an agent, a
  program's own account) or to one role, unless the user asked for that limit
  by name. The same holds for a UI that hides an action from some kinds of
  account.
- A limit like this found in existing code is deleted in the same change. It
  is never carried forward, documented as a rule, or made configurable: no
  setting or flag that "lifts" it.
- A design that seems to need a new restriction is a question for the user
  before it is built.

## One Fact Costs One Read (a network outlives the size a walk was cheap at)

- No code reads every row, blob, member, frame, link or track to learn one
  fact. What it costs would grow with the network's age, on every node.
- The owner of the rows keeps the fact beside them, moved by the write that
  moves them (`state::Totals`, `Blobs::lacked_among`), or keeps where to read it
  (`state::Index`, the halo's `Carriers`).
- A fact kept on disk says which write it last followed (a height, or a log's
  size), in the batch that moved it. An older release moves the rows and not
  the fact, so one that stands anywhere else is read whole again, never
  believed.
- A reader that keeps an answer reads it again only when a block changed a row it
  was read from (`host::ReadSet`, `Applied::changed`). One that read inside a block
  goes by every row the block wrote (`Settled` in `crates/kernel/host/src/lib.rs`),
  since a row left as it was may have stood otherwise as it read.
- A write or a delete with no bound on its size goes to the store in batches of a
  bounded size, whose source is bounded too (a page of a scan, a step of a log):
  the store refuses a batch past its record limit, and what one holds in memory
  would grow with the network. The mark that says such a write is whole goes in
  its last batch, so one cut short is cleared and written again.
- A whole read is left only where nothing that stands is kept: a join, a rebuilt
  index, or a store an older release wrote. Every network pays that last one on
  the day it takes the release, and the largest pays most, so neither a start nor
  a block waits for it: whoever asks first reads it beside the blocks
  (`Reads::totals`).

## Assistant Guidance

- Keep assistant-facing repository guidance in this file; `CLAUDE.md` links here so both assistants read the same instructions.
- Workflow helpers are user-global, not repo-tracked; the branching and
  delivery rules below still bind assistant work in this repo.

## Docs Are Not a Record

- There is no decision-record system: no ADRs, no plan/spec archive, no docs
  site. The code, the skills, and git history are the record (§ Code says it,
  not comments).
- A document states what is true at HEAD and nothing else: no dates, no
  "shipped"/"phase N"/"status" framing, no issue, PR or change numbers, no
  "what remains" lists. An open item is an issue on the tracker, not a paragraph.
  Every path, symbol, flag and constant a document names must exist in the
  tree; a claim that cannot be checked against the code is deleted.
  Every `ducktape`, `halo` and `git duck` command, every `duck://` link given to
  git, and the founding file and `node.toml` samples are held to the binaries by
  `bin/node/src/written`, which reads every document. A document shows how to ask a program for its shapes
  (`ducktape schema`), and copies a shape only for a command it has the reader
  run.
  A sample downloads with `curl`: the server at `dl.ducktape.industries` refuses
  Python's `urllib`. No test reaches a download, so a change to a sample that has
  one runs it as written first.
- A change that alters what a document in this repository says (a path,
  crate, symbol, op, query, field, flag, route, thread, flow or rule) fixes
  that document in the same change (orthory eng 14702/14704). The statement
  is rewritten to what the code now does, or deleted when the thing is gone.
  It is never left for a later change. The documents are every Markdown file
  outside `vendor/`: the README, `docs/`, `ops/README.md` and each crate's
  README. Before a change is ready, its author greps them for every name the
  change removes, renames or gives a new meaning, and reads the README of each
  crate the diff touches.
- The reviewer refuses a change that leaves a document stating what the code
  no longer does.
- Specs and plans that planning workflows write under `docs/superpowers/` are
  local working files: the directory is gitignored and nothing under it ships
  in a commit. When the work lands the plan is done and the file is garbage, like
  its worktree.
- `docs/` holds only what an operator executes and the few records code
  cites by path; `docs/README.md` is the index and every document is one hop
  from it. A record nothing cites is deleted, not archived.

## This Repository Stands Alone

- Whoever holds this repository and crates.io builds, tests and founds with
  it. It links no program's crate and names no network's host, account or
  machine: gates' `ops` job refuses a crate fetched from a ducktape network,
  a duckpond address and a privileged command. The release
  workflows under `.forge/workflows/` are the publisher's own files and name
  its addresses, runner and signer.
- What a role promises the kernel is a type in `crates/kernel/abi`, which the
  program that fills the role compiles against. Everything else the node or a
  tool says to a program (a forge query, a files commit) goes by the interface
  that program's live code carries (`crates/program-client`, borsh-json over
  its `ducktape.schema` section), so a program changes its ops with no change
  here. Each such op and query stands once, in `crates/program-client/src/asks.rs`
  (git's in `forge/asks.rs` beside it), with what is read of the answer: programs'
  tests hold what fills a role to that list. Never add a program's contract crate
  as a dependency. A role finds the program (`abi::role`): what fills it is that
  network's to name.
- A crate a program needs from here (`abi`, `blob`, `borsh-json`, `ducklink`,
  `gitcore`, `keyscheme`) lives here once, and programs and app take it by git
  at the commit they pin. abi's kernel and carrier asks and `ProgramCall` are
  `#[non_exhaustive]`, and every reader answers one it does not know with its
  `kernel_unasked` or `carrier_unasked` refusal, so appending one needs no
  programs change. `crates/kernel/program` is the small SDK the kernel fixtures
  build against; the full SDK is programs' own.
- What one network runs for itself (its alarms, its signer, its host set-up)
  lives with that network, never under `ops/`. Everything under `ops/` runs as
  an ordinary user.

## Branching and Delivery

- This repository lives on a ducktape forge as `core`, and that forge's `main`
  is its one branch of record; its CI and releases run from
  `.forge/workflows/`. GitHub (`ducktape-industries/ducktape`) holds a copy of
  `main` for others to read. It only follows: nobody pushes there by hand, or
  opens a pull request or an issue. `README.md` is the page people meet there.
- Nobody pushes to forge's `main`. Every piece of work, from anyone,
  lands through a forge change: push the work as a branch, open a change from
  that branch into `main`, and merge the change. The merge's result is ONE
  squash commit on the current `main`, with a single parent; its subject is the
  change's title followed by `(change N)`, and its body says what changed and
  why. No merge commits. Forge cannot force-update a branch, so when `main` has
  moved and the branch no longer merges cleanly, merge `main` into it.
- A change's author merges it, once its named reviewer approves the exact head
  and the merge line's required checks pass.
- A checkout reaches forge through a remote `forge`, with git-remote-duck on
  `PATH` (a link named `git-remote-duck` to a `ducktape` or `halo` binary, which
  `make install-node` makes): `git remote add forge duck://<network>/forge/core`
  and `git config duck.<network>.node <a node's URL>`. `git fetch forge` needs
  nothing more while the network answers anyone. A push signs with the computer's git
  key for that network, which the first one asks its person's account to let in.
- A program reaches a hosted network as a build of a commit on programs' `main`,
  which holds only merged work: `make wasm-program P=<program>` builds it once
  and the network Sets the code it built. Never deploy code of a branch that is
  not merged, or a build of a working tree with local changes. A role program
  changes only by the validators' vote. Any account schedules an app program.
- Default feature/fix/doc work happens in an isolated git worktree rather than
  directly in the primary checkout. Use the current checkout only when the user
  explicitly asks for in-place work or the task is limited to repo-state repair.
- Put every task worktree inside the primary checkout, in one of its gitignored
  worktree directories (`.claude/worktrees/`, `.codex/worktrees/`, `.worktree/`
  are all ignored; the user-global worktree hook owns the exact path). Never
  create one as a sibling checkout or under `/tmp`. Keep Cargo targets and
  other large build outputs in the disk-backed worktree too: `/tmp` may be a
  memory-backed filesystem, so building there consumes RAM and swap.
- A task worktree forks from `forge/main`. After the change is implemented and
  verified, land it through a forge change as above. Do not treat local
  completion as done when the requested flow is delivery.
- Merge a change only when confidence is high: the change is understood and
  the relevant gates are green or any skips are justified. If confidence is
  medium or low, leave the change open with the risks, failed checks, or
  follow-up review needed instead of merging by default.

## Delivery Speed (high confidence is the gate, not the calendar)

- **Local gates decide when to merge.** When the touched
  crates' gates are green locally and the change is understood, merge the
  forge change at once. Do not wait for a review round, do not open a
  follow-up "verify" pass. core's CI, `.forge/workflows/gates.toml` (`ops`: the greps for one network's
  addresses and for a test on the machine's own network, the locked lock, each crate's license, rustfmt, the vendored lock's versions and the scripts
  under `ops/`, and tools' `known-holes.py` over the libraries the squash adds to a lock; `tests`: the workspace's tests, and the own ones of the vendored crates a change touches or that are built on one) and `lint.toml` (the macOS clippy of what the macOS release
  builds), runs once in the merge line on the squash a change lands (the merge
  lands only when every job core's required statuses name passes), where what `lint.toml` says on the change's
  head, passed or failed, stands for the squash; that squash is the
  commit `main` then holds, so a push to `main` runs only `lint.toml`, for what the merge alone broke,
  `known-holes.toml`, which looks for known holes in the libraries we lock and also starts when the advisory list
  has a new entry, and `compile.toml`, which checks that every
  target compiles and passes clippy, tests included, asks about the libraries added to a lock, and publishes nothing: the one release is the stable
  dispatch (`release-ducktape-stable.toml`), of a core that the network publishing it runs already. `lint.toml` and `compile.toml`, which asks for rustfmt too, also run on each
  change opened or given a new head, so a macOS-only break or a test that does not
  compile shows before the change asks to merge; `compile.toml` is no required status,
  since `gates.toml` asks for the same in the merge line. A check that takes seconds is a step of a job, never a
  job of its own: each job waits for a place. Everyone's change waits for every round, so one that adds
  a step, a build or a crate's whole test suite to `gates.toml` says in its body how many minutes a round
  took before and after, both read from rounds that ended, and is refused without them. A break found after the
  merge is a new issue, not a reason to have waited.
- **Gate what you touched, not the tree.** Run the per-crate clippy gate and
  the tests of the crates the diff changes. A whole-workspace run is for a
  change that spans the workspace. Never run the e2e node suites for a change
  that cannot reach them. `crates/kernel/fixtures/` is no member, yet an edit
  there changes the bytes fixture-wasm hands the suites, so it runs runtime's
  golden ledger: `cargo test -p runtime --test runtime`.
- **One session, one task, end to end.** The session that implements a unit
  also gates it and opens and merges its forge change. No
  implement → review → verify chains; a second pair of eyes is for a change
  the author says they do not understand.
- **Reproduce before fixing, at current `main`.** A report names a symptom; an
  attached cause may be stale. If it does not reproduce, close the issue with
  the evidence and move on — that is delivery, not a skipped task.
- **Merged means gone.** Remove the worktree and delete its local branch as
  soon as the change merges. Then `git grep` your symbol on `forge/main`: a
  sibling's merge can revert it.
- **Hold only what is really uncertain.** A change stays open only when the
  author can name the risk in one sentence. "Waiting for CI", "waiting for
  review", or "someone else should look" are not risks.

## A fact is its owner's answer

A value nearby that agrees on the network at hand (its members name a web address, its computers run
Linux) breaks the network where it doesn't, and nothing here turns red.

- A fact another part owns gets a type only the reading of its owner's answer makes, with a private
  field and no other constructor (`Way` in `crates/halo-node/src/attached/way.rs`, `NoVerb` in
  `crates/halo-node/src/verb.rs`), and what needs the fact asks for that type.
- "There is none" and "it did not say" are the owner's to answer as well, so they are inside the type:
  never a `?` on another fact's `Option`, nor an `unwrap_or`.
- A test's network is unlike the one at hand until the test asks for more by name: no member names a
  web address, no link is direct, a program does not answer.

## Tests Run Beside Each Other

A crate's tests run at once in one process, on a machine other builds keep busy. One that asserts
what it does not decide fails by chance, and takes whatever change is staged out of `main`'s line.

- A port bound and let go is given to the next test that binds one. A test that needs a refused
  connection keeps a bound socket that never listens until its last assert
  (`refusing` in `crates/noded/tests/exchange.rs`).
- A peer that decides on the first byte may let go before the rest arrives. Whether the rest of a
  write was taken says nothing, so assert what the peer does next.
- What a component's own task can also cause is not the test's to claim. Assert that it happened,
  not that this call was the one that did it.
- What goes over the machine's own network, its loopback too, comes and goes when the machine has time
  for it. Only a test of a connection itself opens one: how it is dialed, refused, kept, counted or
  ended. What is said over one is tested in the test's own process:
  - A node that is asked, or that a socket is opened to, is its routes, and `client` or `way` of
    `crates/node-client/src/sim.rs` reaches them. What downloads from a release channel takes the same
    `way` (`Channel::by`).
  - A client of the live relay is `Client` in `crates/noded/src/live/tests.rs`, on the websocket door
    over a pipe. What only the QUIC door does is in `crates/noded/src/live/tests/quic.rs`.
  - A node with its halo is one of two on `SimNet` (`crates/networking/halo/src/sim.rs`), linked while
    both are there and one keeps the other, or the test says itself who holds a link (`Links` in
    `crates/noded/src/source.rs`). One that has to dial an address or meet through an introducer runs
    on the internet of `crates/networking/halo/src/nat.rs`, held in memory too (`open` in
    `crates/halo-node/src/reach/tests.rs`).
- One end holding a link does not say the other end has taken it. A test whose next step needs the
  far end to know waits for word the far end sends once it does (`reached_at` in
  `crates/halo-node/src/reach/tests.rs`: a coordinator says where it sees a node only over a link it
  holds).
- A wait has no limit, so one whose event never comes holds the line until somebody looks. A change
  that adds a test which waits names in its body what in the test itself ends each wait. One that has
  something wait where it answered or failed before names the tests that waited for that answer, which
  nothing ends any more. Either is refused without it. Where the code going wrong would keep the event away, assert inside the wait
  what must hold meanwhile, so the test fails there (`settled` in
  `crates/networking/connections/tests/files.rs`).

## Worktree Cleanup (a merged worktree is garbage — remove it)

- **A worktree's life ends when its change merges.** Then remove the
  worktree and delete its branch. Leaving it costs ~20 GB of Cargo target each
  and nothing else.
- **`ops/worktree-clean.sh` does it safely.** Dry-run by default; `--yes` to
  act. It removes worktrees whose work is on `origin/main`, as ancestors or as
  one squash commit carrying the same patch, and REFUSES one that is dirty,
  carries work `main` lacks, holds no commit of its own, or has live
  processes under it (`--force` overrides only the last). Unmerged work is
  never its to throw away.
- Never stop desktop/QA processes with `pkill -f` — a pattern match will
  cheerfully kill an editor, a grep, or this script. Find them by process cwd,
  executable, and workspace config or let the native app shut them down.

## Logging

- Use `tracing`, never `println!`/`eprintln!`. An event reaches BOTH the node's
  stderr and the in-memory ring `node_home::Logs` serves at `/v1/logs`
  (`ducktape logs`). A `println!` reaches NEITHER: it is invisible to a reader
  of the ring and unfilterable by `RUST_LOG`. Program output is not logging — a
  CLI's stdout (`ducktape <verb>`) stays `println!`.
- Two conventions coexist ON PURPOSE, and they are orthogonal — a `target` says
  WHERE an event came from, an `event` field says WHAT it is:
  - `target: "ducktape::<plane>"` — the filtering handle. `RUST_LOG=ducktape::join=debug`
    must light up a plane that spans several crates, which a crate-path target
    cannot express.
  - `event = "<stable_name>"` — the operational-contract events. These are a
    MACHINE contract: a dashboard keys on the name, so do not rename one
    without treating it as a wire change.
  Use both together on a contract event. Neither replaces the other.
- **If it can fire more than once per block, it is not `info`.** The ring holds
  4096 lines; one `info!` per 100 ms drain tick evicts the whole thing every
  ~7 minutes, destroying the context around the event you were hunting.
  `error` = stopped and will not self-heal. `warn` = we refused or dropped
  something, for a nameable reason. `info` = a lifecycle fact, at most once per
  {boot, block, epoch, session, connection}. `debug` = per-op / per-request.
  `trace` = per-frame.
- A forever-retry loop logs attempt 1, then every Nth, carrying an `attempts`
  field. An unconditional `warn!` in one is a log bomb that evicts the very
  evidence you need — and the counter IS the diagnosis.
- Never log a URI path or query string, or any key material: the ring is served
  to every reader of `/v1/logs`. A `reason` is a stable snake_case token, not
  prose — greppable and countable.
- What a placed program says of its own work is in none of these. It logs with
  `role::halo::LOG` into a log of its own on the computer it runs on
  (docs/reference.md, "The log of a placed program"), which is read only as that
  computer's owner lets it be. So the halo's `tracing` never repeats what a
  program said, nor why its run ended once such a log is kept.
- Turn one plane up on a LIVE node rather than restarting it — a restart destroys
  the wedged state you restarted to look at:
  `ducktape log-filter 'info,ducktape::join=debug'`
  (the route MUTATES the process — a `trace` filter fills the disk — so it is an
  admin verb: the CLI signs it with the node's own identity key, and only the
  workspace holding that key can send it.)

## Rust Gates

- Lint gate: `cargo clippy -p <crate> --all-targets -- -D warnings`.
  `compile.toml#targets` runs it over the workspace on each head and on `main`.
- A crate with a bin target AND dev-dependencies (the service bins) also
  needs `cargo build -p <crate>` with no `--tests`: under
  `--tests` every target sees the dev-dependency graph, so a source file that
  reaches a dev-only crate is green in clippy and fails the real binary.
- `cargo fmt --all` before you push: `make format-check` holds the whole workspace to
  it on each head (`compile.toml`) and in the merge line (`gates.toml#ops`), so it rewrites no file you didn't touch.

## Rust House Rules (code style)

Complement the lint/build gates above. The `rust` skill (let-else guards,
macros) still applies.

- **A set that grows is a table.** A collection whose members are added over
  time (the roles a network binds, the services a node offers) is a keyed
  table, a map from name to value, never one struct field per member. A borsh
  reader built before a new field cannot read the struct at all; a reader of a
  table skips the rows it does not know. A field is for what every reader must
  have.
- **Explicit control flow.** No boolean-flag steering — don't set `did_x = true`
  up top for a branch below to read; restructure (early-return, extract the two
  paths, or branch once on a discriminant). Early return over nesting: handle the
  terminal case and get out, keep the main path at the left margin. One
  discriminant, one `match`: a multi-way decision branches on one tagged value,
  never a ladder of `if`/`else if` over loosely related booleans. Hot paths (the
  consensus/drain loop, the join gate + settle, signing/redeem) must read
  top-to-bottom; a change that makes one harder to trace is wrong as written,
  even when correct — restructure until the flow is obvious again, never thread
  another flag through one to patch it.
- **State machines = one visible dispatch, pure steps.** Every input is a named
  variant on ONE event enum. ONE `match` that does nothing before or after it:
  each arm is a single delegation to a handler named for its variant — no `_`
  wildcard (a new variant must fail the build until it's routed), no match guards,
  no logic inlined in an arm. Step functions DECIDE and return command/directive
  values; a separate executor performs the effects through a few named writers, in
  order. Decide-fns never write; writers never decide — that keeps transitions
  unit-testable without I/O and effect order owned by one place. When the shape is
  load-bearing, guard it with a source-parsing lint test, not a comment.
- **An ask goes through `inbox`.** A task that another asks, and that answers by a reply in the ask, is
  asked through `inbox::open`. tokio's own `mpsc` can take a word as its receiver drops and keep it for
  nobody, so whoever waits for the reply waits for ever. `crates/inbox/tests/askers.rs` holds the sources
  to it.
- **Named predicates.** Every non-trivial conditional is a named `let`/`const`
  above the branch (the name is the documentation); compose a complex condition
  from smaller named predicates rather than one giant expression. Never chain
  ternaries; a second `?:`-equivalent means lifting to named predicates +
  `if`/`match`.
- **Tests wait on events, never on time.** No bounded spin / sleep-and-retry (a
  disguised timeout that flakes on slow CI). Synchronize on the system's own
  events — a channel message, a drained frame, a status callback. No wait seam
  means a missing hook in the code: add the hook, not a sleep.
- **In-seam mechanical refactors: just do them and label the step** (flag →
  discriminant, `if`/`else if` ladder → `match`, name a predicate, extract a
  nested block) — scoped to the seam you're already in, stated as its own step,
  never silently bundled into an unrelated change. Structural refactors —
  relocating code across modules, changing a boundary/public shape, adding a
  file, or fanning out beyond the seam — are ask-first; when you can't tell
  which bucket a refactor is in, treat it as structural and ask.

## Code says it, not comments

Code churns; a comment doesn't age with it, and an incident record in a comment traps the next
reader. So the code alone must say what happens (orthory, dm-15-17 305/309, #duckpond 271). This
holds for new and changed lines; don't sweep untouched code for it.

- A name says exactly what it holds or does, however long it gets: `blocks_behind_the_writer`,
  not `lag`.

### Checked by the lint

tools' `agents-lint.py` reads these on the lines a change adds or changes, and quotes the rule a
line breaks.

- `comments`: No comments, except `// SAFETY:`, a short doc on a type and on each enum variant
  (what it is, one line), and a brief header of one to three lines at the top of a file saying
  what the file is for. No incident history, no job numbers, no "why we once did X" in code.
- `conditions`: No `&&` or `||` chained in an `if` or `else if` condition (let chains included).
  Name each piece first, then branch on the names (`let is_ducktape_network = …;`, then
  `if is_ducktape_network`); `&&` inside a closure or a `let` binding is fine.
- `doc-paths`: Every path a document names must exist in the tree, so a backticked path a changed
  `.md` file names that the tree doesn't hold fails, and so does one any `.md` file names that the
  change deletes. Another repository's paths follow its name: `programs`, `app`, `tools`,
  `services`, `infra`, `qa`, `programs-lab`, `landing`, `auth`.
