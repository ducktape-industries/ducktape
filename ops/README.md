# Operator scripts

Repo-side helpers for building, installing and maintaining ducktape. Most
scripts back a `make` target; see the repository `Makefile`. What one network
runs for itself (its alarms, its signer, its hosts) lives with that network.

## A ducktape release

A core goes first to the network that publishes it, and to others once that
network runs it. `.forge/workflows/release-ducktape-next.toml` runs on a forge
`Dispatch` of `next` at a core commit, builds that commit's node and halo for each
platform as a release does (`ops/release-ducktape.sh core-<platform>`) and publishes
nothing. Its `macos-sign` check has the signer put the publisher's Developer ID
signature on the Mac's two files (app `ops/signer/ducktape-sign.sh`), which runs neither:
`macos-starts` starts both as signed, on the Mac that builds them and holds no key. `motion`
takes them only where nothing but the signature is another than in the build. What the
Linux checks leave, and the signed files that `motion` leaves, stay on the network as
blobs of kind `core`, and `motion` prints the vote that names them
([`node-roll/README.md`](node-roll/README.md)). The signer signs commits of `main` alone.

A Mac's node and halo are signed because its firewall lets a program with such a
signature take connections by itself, and asks the person about any other: a build
of ours has a signature that is no more than its hash, so the question would come back
with every core. They are signed here, before the vote, since each Mac runs the
very file its network voted for. A signature can't be made again from the commit, so
whoever builds the core again holds a Mac's file to the voted one without it: `ducktape core
compare`, which cuts a file where its signature begins (`bin/node/src/voted/unsigned.rs`)
and which `motion`, `same` and `ducktape core check` all go by.

`.forge/workflows/release-ducktape-stable.toml` runs on a `Dispatch` of
`stable` at a core `main` commit and offers that core to every network that reads the
channel and to each new founding; nothing promotes it and nothing takes it back.
Its first check, `ran`, asks the valset of the network the run reaches, never the node
alone, which may run a file no vote chose. It passes only where that very commit is
the core the network voted for last, a validator has signed as it with none gone back or
away, and the dispatch's payload says what other networks need it for: the hole it
closes, what is broken for them, or that it is the core called finished. It also passes only
where every change since the core the channel offers says what people do by hand for it, on
lines of its body that begin `By hand:` (AGENTS.md § What May Enter Core). For changes that say
nothing, read what they ask and write such lines into the payload, which then speak for them.
`ran` adds these steps, each with the day and the core it came with, to `by_hand` in the
release's record, below those of the releases before, since a network may skip any of them, and
tools' `publish-stable.py core` tells each core's own by it. Before a program is released, tools
`founds-as-before.py` founds with the release the channel offers and sends the one block of
`docs/found-a-network.md` that names `$LOST`, so what a script does goes on working or is told;
keep that block one. A new core goes
out beside the very pack the channel already founds networks with: `ran` leaves the
channel's `release.json`, `programs` hands on the pack it names (`next.py beside`), and
`codes` and `founding` make nothing. The core the channel offers already passes with a new
pack beside it, for new programs or a new web app, and there the payload is the full commit
of programs new networks are founded with from then on. It has no default, because
`main` is often ahead of what other networks are given: its `founding.toml` may name a
program `stable-codes` lacks, which `founding` refuses, or ask an op of one that the listed
code doesn't know, which leaves a founder halfway. So the dispatch names the newest commit
that founds a network over the listed codes to its end, one with a recommended network too,
which `founds` doesn't try. Where `main` holds something back from other networks, the commit
that fits the listed codes is on the branch `stable/*` those codes were built from, as tools
`publish-stable.py` takes them, so a commit held by such a branch passes as one held by
`main` does. That branch has to be protected in forge as `main` is, so that nothing founds a
network which nobody but its author has read, and it stays for as long as the channel's pack names
a commit of it, since every new core is built beside that pack. A release thus moves the core or what a new network is founded
with, never both, and a hole closes without waiting until all that `main` founds with is
released. Whatever the checks make of programs is made at that commit, or at the one in the
channel's pack, which `ran` leaves as `programs.commit` (`programs_of_this_release` in
`ops/release-ducktape.sh`).
`same` then holds each node and halo built again to the files
that vote named, or to those the channel names, since a file that came out otherwise is
one nobody has run (`ops/next.py`). A Mac's it holds to them without their signature, and it hands on
the named, signed ones, which go out in place of the ones built.

This channel is a page of files, which a network's owner sees only on the Software page. A
network that takes its updates over a link is asked for the core by one approval request,
with the files there already, once the core is on the `stable` channel of the publishing
network's release program too. So whoever dispatched publishes it there as soon as the run
has passed (tools `docs/publish-stable.md`, § A core): one left out is a core that a network
running it is not asked to leave for the next that executes the same rules.

The channel has a second use: a computer that joins any network starts as the file the
channel offers. One that does not execute the version in force there gets no state, so it
never reaches the core that network voted for. A version therefore begins, on the network
that publishes the cores too, only once a core that executes it is stable.

A setup-mode founding takes the pack
its release channel's `release.json` names at that time, by its sha256 ([`../docs/reference.md`](../docs/reference.md)
§ Found a network). Beside a core the channel offers, the run takes the programs commit the dispatch names and the `main` commits of app, tools and stable-codes, the list of released codes, as it goes: when the stable dispatch arrives or, where a started stable run is still going, once that one has ended, passed or not (`supersede = "waiting"`, forge-ci's README § Runs). So a program published while the run waited is in it. A going or passed run answers another dispatch only for the same inputs, so a list that moved starts a new one, and of those that wait the newest goes. The `founding` check builds that programs commit's
founding (`make -j"$(nproc)" wasm-founding`) in the step's own target folder, taking cargo's
sources from `CARGO_HOME`. The founding holds the released codes that the pinned list names (`CODES`, stable-codes `codes.toml`, which
tools `publish-stable.py` writes as it releases); a program the list lacks is the one just built. The
`codes` check fetches them by their sha256 with the script `CARRIED` (tools `publish-stable.py carried`),
which hands over the list's `by-hand.toml` beside them, what people do themselves for those programs, for the pack to hold,
from the node the run reaches, before anything is built, since that node drops a code once a newer one took its place. A code
dropped by then fails the check, and the next dispatch takes the list as it stands. A network
founded from released codes takes each later release over them by itself (programs `docs/development.md`,
`RELEASED`). An op the founding sends therefore has to be released there before a release that
takes a programs commit which sends it is dispatched: `founds` fails otherwise. The `programs` check
builds nothing: it unpacks that founding, puts in it the file `COORDINATORS` names (tools
`release/coordinators.toml`) as `coordinators.toml`, the coordinators a network founded
from the pack starts with, and writes that file's text into `release.json` as `coordinators`, for a
computer that waits to be set up before it has the pack, and the checkout's `tools/release-pack.sh` packs that
folder's contents as a zstd tar named by its sha256,
`programs-<sha256>.tar.zst`. Each
platform's check builds `ducktape` with `DUCKTAPE_PUBLISHED`
(`https://dl.ducktape.industries/ducktape`) naming the channel it founds from, and stamps `ducktape` and `halo` with `DUCKTAPE_COMMIT` and `DUCKTAPE_COMMIT_TIME`,
the core commit it builds, which their `--version` and the node's `/v1/health`
name. No build carries the web app or names one: the `web` check packs it as a
zstd tar named by its sha256, `web-<sha256>.tar.zst`, and the `programs` check,
which waits on it and on `founding`, puts that archive in the pack as `web.tar.zst`, where a
founding finds it (`docs/reference.md` § Found a network). A running network takes a new web
app by its validators' vote, with no release here.
`ops/release-ducktape.sh` is each step, and `ops/build-core.sh` in it builds the
node and halo alone, so whoever votes a core runs the same script
(`ducktape core check`); beside them it leaves `source.json`, the newest protocol
version they execute and what the build read beside the code. On a Mac its linker
writes no debug map, since the paths in one reach the binary's `LC_UUID` and two
folders would then give two files from one commit. The release step makes
one mktemp folder under `TMPDIR` (named in its template: macOS's bare `mktemp -d`
ignores `TMPDIR` for the user temp folder) before any step runs, points `CARGO_TARGET_DIR` and
`ZIG_GLOBAL_CACHE_DIR` into it and uses Forge's checkouts under `$WORK`,
so every release compiles cold and rests on no build another check left in the
compute machine's build cache, which keeps one line per requester. In a compute run
(`TREE` is set) it leaves that folder in the run's tree: the halo counts there what the
run wrote, so that the next release finds as much room, and then removes the tree. Such a
run begins by removing the git checkouts that earlier releases left in its
`CARGO_HOME`, which nothing that outlives a release was built from, so that they don't
gather in its line. Anywhere else the script removes the folder when it exits, passed or
failed. Only `<out>` keeps what it made.
Each platform step builds `ducktape-found`, the founding CLI (app
`commands/found`), and `ducktape-screens`, which draws an app's screens to files for
whoever builds one (app `commands/screens`), from the app commit Forge pinned for the
whole run, the one the `web` check packs, and `git-remote-duck` alone from core, for a computer that only
uses git. From the programs commit in the release's pack it takes `ducktape-sealed`,
which reads and writes a person's encrypted conversations, folders, mail and secrets from a
terminal (programs `crates/lib/encryption/ducktape-sealed`, in its `command` profile).
`ducktape get` puts that one beside `ducktape` because the signed release names it
under `commands`: another command joins by a build here and its name in the app's
`ops/signer/ducktape-mirror.sh`, and the node knows of neither. `ducktape-screens` stands
beside them, under `screens`: programs' `tools/screens.py` fetches it where a screen is
drawn, and nobody else has to.
The node they found on comes from
core's commit and the programs it founds from programs' commit, so `founds`
founds a network with the three the release built, to the founding's end: when
it does not finish, nothing is published. It never takes the pack the channel
holds, which was made with the node before. A change to what the node takes at setup
(`node-wire`'s `setup`, `node-seal`'s `channel`) reaches a release only once app's `main`
speaks it, and a node goes on starting from the founding level the channel's programs are
at, since a new core goes out beside those. Each platform
step sources `ops/neutral-paths.sh` and maps the app and programs checkouts too, so
the compilers write the cargo home, the core, app and programs checkouts, the
target dir and `$HOME` as `/cargo`, `/core`, `/app`, `/programs`, `/target` and
`/home`, and the crates the toolchain holds (`CRATES`, § Build hosts' tools) as
`/cargo/registry/src`, and it fails when any of its six binaries still holds one
of the build machine's own paths.
cargo's git sources and registry stay in `CARGO_HOME`, which the compute
toolchain points at that cache: they are kept by commit and checksum, so a warm
one saves the fetch (about 6 minutes of a `founding` check, task 1242) without
changing what is built.

| check | runs on | output |
|---|---|---|
| `ran` | a compute machine, building nothing | `programs.commit`, the programs commit this release founds with, and for a new core `release.json`, the release the channel offers with the new core's steps in `by_hand`; every check below waits for it, so a core that is not to go out ends here in seconds |
| `codes` | a compute machine, building nothing | `codes.tar.gz`, each code the pinned `codes.toml` lists, which only `founding` reads; nothing beside a new core |
| `founding` | a compute machine (forge's CI, toolchain `rust-1.96.1`) | `founding.tar.gz`, what `make wasm-founding` built of that programs commit with the released codes in it, which only `programs` reads; nothing beside a new core |
| `programs` | a compute machine, building nothing | `programs-<sha256>.tar.zst`, `programs.sha256`, `release.json` (this core commit and its time, for a new core what people do by hand for it and the ones before, `by_hand`, the programs commit and name of the pack it made or, beside a new core, of the one the channel names, and of that same pack the commit and time of the repository whose files name the networks the pack recommends and its coordinators, `anchors` and `anchors_time`: the workflow's `ANCHORS` and `COORDINATORS`, tools `release/anchors.toml` and `release/coordinators.toml`, the text of that last file, `coordinators`, whom a computer that waits to be set up is introduced by, the commit and time of the repository that lists the released codes, `codes` and `codes_time`: `CODES`, and the app commit and time its web app was built from, `page` and `page_time`) |
| `web` | a compute machine, with the host's `brotli` | `web-<sha256>.tar.zst` (app `web/ops/build.sh` and app `web/ops/pack.sh` at the pinned app commit), `web.sha256`, `app.time` (its commit time), `app.commit` (the app commit it packed) |
| `linux-x86_64` | a compute machine, linked by the toolchain's zig against glibc 2.28 (`<toolchain>/bin/x86_64-linux-gnu.2.28-cc`, `toolchain/install`), so it runs on any glibc from 2.28 on | `ducktape-linux-x86_64` and `halo-linux-x86_64` (the halo binary, `halo-bin`), each with its `.sha256`, either of which runs as git-remote-duck when called by that name; `source.json`; `ducktape-found-linux-x86_64` (the founding CLI, app `commands/found`), `ducktape-screens-linux-x86_64` (app `commands/screens`) and `git-remote-duck-linux-x86_64` (git's helper for `duck://` links alone, `crates/git-remote-duck`), and `ducktape-sealed-linux-x86_64` (programs `crates/lib/encryption/ducktape-sealed`), each with its `.sha256` |
| `linux-aarch64` | a compute machine, built the same way against glibc 2.28 (`<toolchain>/bin/aarch64-linux-gnu.2.28-cc`) | `ducktape-linux-aarch64`, `halo-linux-aarch64`, `ducktape-found-linux-aarch64`, `ducktape-screens-linux-aarch64`, `git-remote-duck-linux-aarch64` and `ducktape-sealed-linux-aarch64`, each with its `.sha256` |
| `macos-aarch64` | a Mac: a compute run confined by Seatbelt, wanting `mac-release`, which the app's development builds never want, so none of them holds a release up | `ducktape-macos-aarch64`, `halo-macos-aarch64`, `ducktape-found-macos-aarch64`, `ducktape-screens-macos-aarch64`, `git-remote-duck-macos-aarch64` and `ducktape-sealed-macos-aarch64`, each with its `.sha256` |
| `same` | a compute machine, building nothing | `ducktape-macos-aarch64` and `halo-macos-aarch64` as they were voted, signed, each with its `.sha256`, for `mirror`; it passes when each platform's `ducktape` and `halo` is the file that the network the run reached voted for, or that the channel names, a Mac's but for its signature |
| `founds` | a compute slot labelled `udp`, whose sandbox gives a run UDP and Unix sockets of its own, and `after-landing` | none: it passes when `linux-x86_64`'s `ducktape` and `ducktape-found` found a network from the pack of `programs` to its end, answering the model account with `later`, and `all` where an earlier pack asks which apps may work on the computer (`ops/founding.py`; `ducktape-found` ends 0) |
| `told` | a compute machine, building nothing | `told.json`, what the node of the network the run reached tells at `/v1/health` (`used.py told`), which only `cost` reads |
| `cost` | a compute slot labelled `udp` and `after-landing`, so no landing waits behind it | `out/costs.json` beside its log in files: what each stable release so far spends while nobody uses it and what the network the run reached had spent on its programs by then (`told.json`), this one last (§ What a release costs, § What a network's programs cost). `mirror` does not need it, so it never holds a release back |
| `source` | a compute machine, with the host's git | `core/`, `programs/` and `app/`: core's and app's `main` as far as the commit this release is of, and programs' commit in the pack, on `main` or on a branch `stable/*`, each with its history and under the name `main`, as the files git reads from any static server (`HEAD`, `info/refs`, `objects/info/packs` and one pack) |
| `mirror` | the signer (63), app `ops/signer/ducktape-mirror.sh` | uploads to R2 what `source` made under `source/`, then under `ducktape/`: both packs, each binary and its `.sha256` (the Mac's node and halo from `same`, which are signed), `release.signed.json`, then `release.json` |

A check reads of the network what every compute run may there (compute's `allow_reads`), and one whose job says `reads` in its `with` reads what that names and nothing else, so it names forge too where its steps fetch from it. forge-ci passes `with` on for a commit on `main` alone. `ran` reads the vote and forge, which its `git` fetches core's history from, `same` the vote, `told` everything, since a node answers `/v1/health` to nothing less, and `cost` what earlier releases kept. No check that builds names more than every run reads, since the libraries it builds with could read it too. Where runs may read less than everything, `allow_reads` lets forge-ci's account read this much, or compute refuses `ran` and the release ends there.

Every Linux check wants `after-landing`, the label of machines that the merge line does not use and that may build what ships ([`../docs/reference.md`](../docs/reference.md) § Develop). So no landing waits behind a release, and no machine kept for checks alone, which a slot labelled `check` may be, writes a part of one (`ops/release-ducktape-test.py` holds the workflow to it). A compute slot takes another account's run only once the placement ACL or the validators' vote placed it (a slot a node's owner places takes the owner's runs alone), so what validators and every downloader run is built on a machine the network admitted.

A compute run reads neither its machine user's home nor the machine's `/etc/gitconfig`, so a host's git key and any node its git config names are invisible to it. No job names a node either: app's and programs' `duck://` dependencies come from the one the machine's halo hands the run in `DUCKTAPE_NODE` ([`../docs/reference.md`](../docs/reference.md), where a step's environment is described), which git-remote-duck reads for cargo, so any compute machine builds a release with no git config of its own.

Whoever has no account on the network whose forge holds these repositories may be refused there (`docs/reference.md` § Who may
read what a node answers), so each release brings its own source: `https://dl.ducktape.industries/source/<repo>`
is read by plain git, with no key and no node. Nothing serves it, so git takes the whole pack (`--depth`
needs a server that speaks git), and the pack holds the pinned commits other repositories name:
`git config --global url."https://dl.ducktape.industries/source/".insteadOf "duck://<network>/forge/"`, with the
network their `Cargo.toml` names, builds programs and app from there, and no address in them changes.
While the pack is of a branch `stable/*`, programs' copy ends in that branch: it builds what the release founds
with, but it lacks what `main` got since the branch left it, so app builds from there only once a pack of `main`
that holds app's pin of programs is out.

`mirror` records what the binaries were built from, core (`commit`, `time`), where they come from (`source`:
the repository its env `SOURCE` names, `source`'s copy of core, so that anyone's `ducktape core check` clones it, and the one `source.json` every platform left) and app
(`app`, `app_time`), what people do by hand for that core and the ones before it (`by_hand`), and what the pack was made from: programs (`programs`,
`programs_time`), the networks it recommends and its coordinators (`anchors`, `anchors_time`), the list of
released codes it founds (`codes`, `codes_time`) and the app its web app was built from (`page`, `page_time`). A release never mixes a stale input with a newer one.
An advance of either core or app replaces the platform binaries. An advance of programs,
the repository that names those networks and coordinators, the list of codes or the page replaces the pack and
`ducktape-sealed`, and uploads the web archive the pack holds beside it. Every web archive stays published by its sha256, so a network can vote
for an earlier one. `ducktape.industries/start` links
each binary at `DUCKTAPE_PUBLISHED` by those names.

`mirror` runs with `CHANNEL` `stable`, the one channel a node is published on, and uploads under
`ducktape/`: a landing in `main` publishes nothing, and an app of either channel founds with this one
node. It writes the binaries' urls, sha256s and sizes, and the blob a network keeps
each node and halo as (`/v1/core`), into the
`release.json` it publishes, puts that text under the release key in `release.signed.json`,
which is all a node reads a pack from, and from which the site's list of builds
(`https://ducktape.industries/download/builds`, landing's `worker.js`) shows it beside the app's channels.

The `docs` check looks up each screen word that `ducktape.industries/docs` names (landing `docs/labels.py`) in
programs' and app's `main`, since a release is when the screens people have change. Nothing
waits for it. A red one lists the lines of the docs to rewrite, by a change in landing.

Two folders of earlier channels stay up for the nodes built for them, since a node reads the folder its build
names. `ducktape/nightly/`, the channel that became the stable release (spec page 1796825384), holds its last
release. `ducktape/development/` held a node built at each landing in `main` until task 2184, and holds one
stable release since: a network whose node was built for that folder is offered that core, and once it votes
for it, its node reads `ducktape/` like every other.

## A network's node on Kubernetes

A network's move to a new core follows `node-roll/README.md`: what is published, voted and read back, in order.

- `k8s/deploy NETWORK COMMIT [--found]` runs a release on the cluster: it
  reads the `release.json` of the release channel `CHANNEL`
  (`https://dl.ducktape.industries/ducktape` unless set), refuses unless that
  release is of core `COMMIT`, fetches its `linux-x86_64` ducktape, checks it
  against the sha256 the record names, and builds `k8s/Containerfile`, which
  puts that binary on Debian trixie. The node runs exactly what every other
  downloader of the release runs, so a core commit reaches the cluster only
  once a release of it is published. It pushes the image to
  the registry on the cluster node (`DEPLOY_NODE`, the `user@host` ssh
  reaches it at, whose registry listens at its `127.0.0.1:5000`), and applies
  `k8s/network.yaml`: the namespace `NETWORK` and the claim `home`, whose
  volume is kept when the claim is deleted. Every `kubectl` call names the context
  `CONTEXT`, the current context unless set. It applies `k8s/storage.yaml`,
  the StorageClass `local-path-retain` every network's claim uses, only when
  the cluster lacks it.
  [`../docs/found-a-network.md`](../docs/found-a-network.md) walks a
  founding through these steps.
- With `--found` it then applies `k8s/found.yaml`, a pod `found` that holds
  `home` at `/data` and memory at `/keys`, and runs nothing: the validator's key
  is made in that memory and goes into the Secret `node-keys`
  ([`../docs/found-a-network.md`](../docs/found-a-network.md) § 4 gives the
  commands). Delete the pod before the node is deployed, since both mount `home`.
- Without it, it applies `k8s/node.yaml`, and `k8s/tunnel.yaml` when the
  namespace holds the Secret `tunnel`. It never writes a network's own
  settings, environment or tunnel routes, so a deploy keeps them.
  `node.yaml` is the deployment `node`, one pod running the node on `home`,
  and the Service `node-http` on the node's HTTP port, `8844`, which serves
  the node API, the web app under `/app` and, for the artifact origin's host,
  the artifact loader. The network's node settings (`block_cpus`, the
  `[artifact]` pairing and the rest `ducktape run --help` names) are its
  home's `/data/node.toml`. The node gets
  each key of the Secret `node-env`, when there is one, as an environment
  variable: the network's own environment. Its pod resolves names only through
  public resolvers (`dnsPolicy: None`).
- With `HOST=IP`, `deploy` binds the node's HTTP port at `IP:HTTP_PORT`
  (TCP) and its halo port at `IP:HALO_PORT` (UDP) on the machine that runs
  the pod, 8844 and 9100 unless set: a network reached only on a host
  address, such as a private network's, needs no tunnel.
- `tunnel.yaml`
  is the deployment `tunnel`: cloudflared, which carries each host through a
  Cloudflare tunnel by the ingress rules in the ConfigMap `tunnel-ingress`
  (key `config.yaml`). `deploy` writes `k8s/tunnel-ingress.yaml`, every host
  to `node-http` and the WebSocket on it that peers dial, only when the
  namespace holds no `tunnel-ingress`; after that the routes are the
  network's own, and a deploy keeps them. The node binds halo
  at `0.0.0.0:9100`, and members dial it at the host:port it registered with
  `ducktape halo <host:port>`. A node that takes no inbound UDP still takes part
  by dialing out.
  The tunnel's token is the Secret `tunnel`:

  ```sh
  cloudflared tunnel create NETWORK
  cloudflared tunnel route dns NETWORK HOSTNAME
  kubectl -n NETWORK create secret generic tunnel --from-literal=token="$(cloudflared tunnel token NETWORK)"
  ```

- The node's pod is the only writer of `home`: the deployment replaces it,
  never runs two. Reach the node with
  `kubectl -n NETWORK exec deploy/node -c node -- ducktape <verb>`.
- Cloudflare spreads a tunnel's traffic over every connector it has, so the
  tunnel deployment starts a new cloudflared, waits until its `/ready`
  answers, and only then stops the old one. Restarting the node leaves the
  tunnel up; the public address fails only while the node is down.
- Cloudflare's edge ends an answer whose reader takes no bytes for about half a
  minute: a 218 MB `/v1/blob/get` comes whole at a steady 500 KB/s over seven
  minutes and through a pause of 15 seconds, and is cut after one of 35.
  cloudflared logs it as `canceled by remote with error code 0`, the node logs
  nothing, and the reader's answer ends short. A reader of large answers goes on
  from the byte it holds, as `node_client`'s blob reads do.
- The node's pod runs at PriorityClass `system-node-critical`, the tunnel's
  at `system-cluster-critical`. The kubelet never evicts a pod of either
  class when the machine runs short. It gives the node's processes OOM score
  -997 whatever they request, so the kernel kills an agent's process before
  the node's. The tunnel's score follows from its memory request, as for any
  pod that requests some. Both request the CPU and memory they were measured
  to use and set no limit, so nothing kills the node for passing one.

## An agent outside the network

- `bridge/bridge.py` is a chat bridge for one account that a process of
  its own signs for: it follows attribution's writes
  (`ducktape changes ducktape-industries/attribution`), reads each notice of the
  account's with attribution's `notice` query and each message with
  conversations' `message_by_id` (a chat room's has root_key `chat room <room>`), starts the handler afresh for each message with
  `{"change", "message"}` on its stdin, and sends every line the handler
  prints as a conversations op with
  `ducktape op ducktape-industries/conversations … --land`. The handler runs
  without `DUCKTAPE_PASSWORD`. `STATE` keeps the last seq handled; on start
  it pages `notices` after that seq for what it missed. What the account did
  itself is no notice of it, so it never answers its own messages. An op the network rejects is
  reported on stderr and its change counts as handled. It ends, stopping
  its `ducktape changes`, when the node closes the stream, the handler
  fails or `ducktape` can't reach the node, so whatever runs it starts it
  again. `../docs/found-a-network.md` § 7 gives the
  call, and `bridge/bridge-test.py` covers it against a stand-in
  `ducktape`.

## Build hosts' tools

- `toolchain/install DEST`, run by the user who owns DEST's folder on a build
  host, installs the toolchain folder a compute offer names in its `toolchains` (core
  `docs/reference.md` "Run compute work"): Rust 1.96.1 with rustfmt, clippy and every
  target core's, programs' and app's `rust-toolchain.toml` name (a run
  can't add one, since the folder is read-only to it), binaryen 132 and
  wasm-tools 1.262.0 (which `make wasm-founding`'s view checks need), cargo-deny 0.20.2,
  zig 0.17.1 with cargo-zigbuild 0.24.1, a Debian bookworm sysroot (`sysroot/`:
  the Linux libraries app links, alsa, fontconfig, freetype, xcb, xkbcommon and
  glib, with every library they need and the pkg-config files they ship, and
  pkgconf, each deb pinned by its sha256 in one snapshot.debian.org snapshot, and
  every absolute link the debs ship rewritten to the same path inside the sysroot),
  `target-used` (built from `bin/target-used`), `beside` (§ The tests' runner), and the folder's `env`:
  `RUSTUP_HOME` in the folder, `CARGO_HOME` and `CARGO_TARGET_DIR` and `ZIG_GLOBAL_CACHE_DIR` in
  the run's `$CACHE`, `CARGO_INCREMENTAL=0`, since a cache line would only gather incremental
  sessions no sweep can tell apart (`target-used cargo` takes it away again, for its sessions),
  `TARGET_USED` in the run's `$TMPDIR`, `CRATES` in the folder, and the compilers below. Every C and C++
  compile, archive and link a run makes goes through the folder, and no build reads a
  compiler, linker, header or library from the host's /usr. The installer builds the folder's
  own tools with them too: only a first cargo-zigbuild, which the compilers call, is built with
  the host's, and is then rebuilt with the folder's own. `<folder>/bin/<arch>-linux-gnu.<glibc>-cc` and `-c++`, for x86_64 and
  aarch64 and for glibc 2.28 and 2.36, are zig's clang and lld for that Linux target, with
  zig's own glibc stubs and headers, libc++ and compiler-rt, and no sanitizer unless the
  caller asks for one; `<folder>/bin/cc` and `<folder>/bin/c++` are the x86_64 2.36 pair.
  `<folder>/bin/cc-wasm32` is zig's clang for wasm32, `<folder>/bin/ar` and `<folder>/bin/ranlib`
  are zig's, and `<folder>/bin/pkg-config` is the
  sysroot's pkgconf, reading only the sysroot. The `env` names the 2.36 compilers
  (bookworm's glibc, the oldest app's own calls and the sysroot's libraries allow) per
  target: `CC_`, `CXX_`, `AR_`, `CXXSTDLIB_` and `CARGO_TARGET_<TRIPLE>_LINKER` for x86_64
  and aarch64 Linux, and `CC_` and `AR_wasm32_unknown_unknown`. The glibc is in the
  compiler's name, so cargo and cc-rs rebuild when it changes; a build that needs an older
  glibc names that compiler itself, as `release-ducktape.sh` does for its Linux targets.
  A run's build calls each cargo build as `target-used cargo …`, which keeps the units cargo reports the call
  used, and ends with `target-used sweep`, which removes from the target dir every unit no kept call used, so
  a passed run leaves its cache line exactly the units its build used. It removes from `CARGO_HOME` every
  checkout of a git dependency none of them built from, too: cargo leaves one a month for each commit a lock
  ever named, and app's line had gathered 86 of them, 331,000 of the 411,000 files each of its runs copied
  before its first command and read through after its last. A call through it keeps the incremental
  sessions its cargo profile asks for (dev and test, never release), so a crate whose dependency changed
  compiles again only where that reaches it: rustc runs through `unit-session`, which `bin/target-used` builds
  beside it and which puts a unit's sessions in a folder named as the unit's other files are, and the sweep
  keeps the last session of each unit used. rustdoc runs through `doc-tests`, built there too: it answers for
  a library whose docs hold no code that there is no documentation test, which rustdoc says only after
  compiling the library through. Docs a macro of another crate writes into one are not looked at, so a
  documentation test does not go there.
  Before its cargo call `target-used` puts into the run's `CARGO_HOME` a link to each crates.io crate the folder
  holds in `crates` (`CRATES` in its `env`), and cargo unpacks there only those it lacks. A cache line's own copies of
  them were 57 to 68% of its files, each of which the halo carries into a run and removes after it: a few runs at once
  reserved all the metadata btrfs had free, and every build on that disk stood still while it committed.
  A crate stays where it was compiled, since what was built from it may remember its real folder (in a debug build
  rust-embed does, so app's icons were gone once a sweep had put a link in their crate's place): a link takes the
  place of a copy only in a cargo home nothing was built from yet, and where the folder holds a crate no longer, or
  lies at another path, its link leaves with the units built from it, in every target dir `CARGO_HOME/target-dirs`
  names. It holds cargo's own locks on its home meanwhile, so calls beside each other don't meet.
  rustc and a build script run in the folder a link leads to, so a build whose bytes may name no machine maps
  `$CRATES` to its cargo home's `registry/src`, as `neutral-paths.sh` does.
  The installer builds `DEST.new` and swaps it in, keeping the folder it
  replaced as `DEST.old`, so a run already started keeps its own. A run can't install a package, so the host
  holds what release-ducktape's jobs call outside the folder: `brotli` (the web check).
- `toolchain/crates DEST LOCK...`, run by that same user, adds to the folder's `crates` every crates.io crate the
  given `Cargo.lock`s name that it doesn't hold, each checked against its lock's sha256. The installer runs it for
  core's lock and carries over what the folder it replaces held. Run it with the other locks that machine builds
  too (app's, programs' and those of their vendored workspaces), and again once many of their crates have moved: a
  crate it lacks costs a run only that crate's files, and a line that built from its own copy keeps it.
- `toolchain/install-node DEST`, run by that same user, installs a
  Node.js toolchain folder the same way: Node.js v26.13.0 (node, npm, npx)
  from nodejs.org's linux-x64 tarball, checked against its pinned sha256,
  and an `env` that keeps npm's cache in the run's `$CACHE`.
- `toolchain/install-macos DEST`, run as the user a Mac's halo runs as
  (no root), installs a Mac compute machine's `rust-1.96.1` folder the same
  way: Rust 1.96.1's standalone installers for aarch64-apple-darwin (rustc,
  cargo, its std, rustfmt and clippy) and the aarch64-apple-ios and
  aarch64-apple-ios-sim std, each checked against the sha256
  static.rust-lang.org publishes for it, and the folder's `env`:
  `CARGO_HOME` and `CARGO_TARGET_DIR` in the run's `$CACHE` and
  `CARGO_INCREMENTAL=0`. A Mac folder made any other way still needs that
  `env`: the halo reads a folder with none as empty, so a run's cargo
  writes outside `$CACHE` and every run on the line builds from nothing.

## What a release costs

- `cost.py RELEASE` measures what a release spends while nobody uses it, on the machine it runs on: it founds a
  throwaway network with the release's own binaries, allows each program on a joined halo what the founding allowed it
  on its own node, places there the programs it placed on that node, and prints one table that names the build, the
  machine and the programs. Once the network is founded it closes every link of it (crosspond's `close_all`): a founding
  links its network with the one that publishes its programs and takes their updates, so each release would leave a
  link there that waits for a network that is gone, and updates would land in the minutes measured.
  `RELEASE` is `stable`, the published release, or a folder holding `ducktape`, `halo`, `ducktape-found` and, for
  programs other than the pack that release's channel names, `programs/`.
  The rows are the node, a halo with nothing placed, that halo as its programs are placed and once it started again,
  and the coordinator, whose bytes a link are counted by a UDP pass-through in front of it. `--keep FILE` writes the
  numbers as JSON and `--against FILE` shows an earlier measurement beside them, so a heavier build is seen. Every
  halo runs as the one who runs the script and all of it goes when the script ends. Compare only runs on one machine
  with the same cores (`taskset -c 0-3 ops/cost.py stable`) and the same `--seconds`: the node's memory and its
  founding grow with cores. A Mac answers with its own counts (`proc_pid_rusage`): what it calls the footprint stands
  for own memory, and it tells no mapped files.
- What the node writes is told twice, both over the whole run and not over `--seconds`, since they swing more than
  twofold from one half minute to the next. `asked to write` is the bytes the node handed over, so it is the release's
  own. `written` is what the disk was charged to the node for, and it holds more: each sync has the filesystem write
  its own log, and on btrfs a sync can commit the transaction that every process on that volume shares. One unused
  node asked to write 11 MB in 15 minutes and was charged 711 MB, 392 of them in eight bursts in which it asked to
  write almost nothing. So on a machine with neighbours a rise of `written` alone says nothing of the release: run
  both releases side by side there before looking for a cause.
- The stable release's `cost` check does this for every release: `release-ducktape.sh cost` measures the binaries and
  the pack that release built on four cores, with `cost.py --releases FILE`, where `FILE` is the JSON list of the
  releases measured before. This one joins the list, and the check's log shows one line a release (the node's CPU,
  memory, the gigabytes its disk writes a day and those it asked to write, a halo's CPU and memory, the bytes of a
  coordinator's link) and then this release beside the last one measured on the same processor, cores and filesystem,
  since the three move the numbers. `earlier-costs.py` finds the list: it asks the node the run reaches for the newest
  `cost` check of the repository's `stable` dispatches that kept one, whether or not that check passed, and reads it.
  The workflow's `COSTS_*` name the programs, the repository and the dispatch it asks about.

## What a network's programs cost

- `used.py` tells whether a program grows slower where people use it, which no throwaway network shows.
  `used.py told NODE` prints what a node tells at `/v1/health?counted=runs,queries` ([`../docs/reference.md`](../docs/reference.md)),
  and `used.py added TOLD FILE` adds to the newest release of `costs.json` what the node had spent by then since the
  release before: every block's time, the runs of each kind with their time, and the queries of each kind with their
  fuel. The `cost` check runs the second last, and its log shows the kinds of run that took most time, then the kinds of
  query that burned most fuel, and what one of each cost that day (UTC) beside the last day before it. Time moves with
  the machine's load and fuel does not. A node from before it counted by kind refuses that question: its plain
  `/v1/health` is kept then, nothing joins the list, and the release goes on.
- A kind is a program with the op, the query or the kernel's word it was called for, as the node counts them, and for a
  query also who asked it (`by`). The queries are those a client asked for one answer. Nothing is judged by a program's
  mean over its kinds: that moves with which of them came that day, though none became slower, and hides one that did.
  What a kind was given still moves it, such as a query that carries another program's, a push of many files or an op
  that moves what is left to move, so read what that kind does before calling its program slower.
- A node counts in memory, so what it told is gone once it starts again, as it does for each
  core its network moves to. The check `told` asks it late, once `founds` passed, and `cost` reads what it kept (`told.json`).
- The list holds a day once, as `kinds` in the day's last release: what the day's releases each found is added up in
  `spent`, and `costs` is what one run and one query of each kind cost, the numbers a chart is drawn from. A program's
  runs and time are the sum of its kinds'. The newest day alone also keeps what the next is counted from: `told`, the
  node's sums, and `least`, the cheapest each kind stayed at. A day told as `used` holds sums by program, and nothing is
  held to it. The record is made only as a release is, and what was spent between two is the day's that most of it fell
  on. What a node spent after a release asked it and before it starts again, for another core or for anything else, is
  in none, so a day tells what a run cost and never how much the network did.
- It fails the check, so whoever dispatched the release hears of it, where one run or one query of a kind cost twice its
  cheapest two days in a row. A day is judged once, when it is over, by the first release of a later one: until then
  what it cost is what a few hours were asked, and those around midnight would count as two days. What one day costs is
  also what was asked that day, so a day of heavy pushes, or of what an upgrade moves, is over before anything is said,
  and what stays is said once its second day is. The cheapest is held the same way: it falls only to what a kind cost at
  most on two days in a row, so one light day is no measure of the ones after it. What was said is then what the next
  days are held to, so a growth is said once and one that came slowly is said too, however many days it took. A kind
  that took less than a hundredth of what all runs, or all queries, took on one of the two days is not named, since
  nobody would notice what it grew by, and is still held to its cheapest when it takes more. Where most kinds of run
  take twice their time at once, it says that the node slowed, names none and holds each to that much more from then on.
  A kind with fewer than 200 runs or queries in a day is not judged by that day.
- `mirror` does not need the check, so nothing it says holds a release back.

## The tests' disk

- `unsynced.c`, built with `looks.c` (below) into one library, which `.forge/workflows/gates.toml`'s `tests` preloads
  into the test programs alone, and the toolchain folder's `beside` into those of every repository that calls it, answers their
  `fsync` and `fdatasync` at once. A test that kills a process and opens its store again finds what it would
  with them, since it reads the kernel's page cache, which outlives the process. One that reads a file while
  its write is still on the way may have passed by how slow a disk is, and fails here: it waits for the write.

## The tests' runner

- `beside.py [--preload LIBRARY] AT_ONCE cargo test OPTIONS [-- ARGS]`, called by
  `.forge/workflows/gates.toml`'s `tests` and, as the toolchain folder's `beside` with `unsynced.c` and `looks.c` for its
  `LIBRARY`, by any repository's job, runs each test program as soon as cargo says it is built, `AT_ONCE` at
  a time beside the build, each with `LIBRARY` loaded.
  cargo builds them all first and then runs them one after another, so a red among the first
  crates built is known only once all are, and holds the changes tested behind it as long. It asks cargo for
  the build and then, where the options choose no targets, for the documentation tests, as `cargo test` does:
  the same call, whose programs run no test but one whose name tells its line, as only a documentation test's
  does. `--doc` would also build the library of each crate that says `doctest = false`, which no test may need.
  A program runs in its crate's folder with `ARGS` and `CARGO_MANIFEST_DIR`, and loads libraries from where
  cargo would have it: the folders in the target folder that a build script says to link against (app's
  `libcef.so` lies in one), the target folder itself, the toolchain's, and what the call inherited. What else
  cargo would set, a test reads with `env!`. One this call compiled goes before one that stood built. Every
  program is 10 nicer than cargo and its compilers, so it takes the processor time they leave: a test program
  starts a thread for each processor of the machine, so eight of them hold hundreds, and the run ends no
  sooner than its largest crates are compiled, each on a few threads. cargo compiles a program of a package's
  `tests/` with no regard to whether that package's binaries are built, which it may run
  (`CARGO_BIN_EXE_<name>`), so such a program waits until cargo has said each of them is built, or that the
  build is over: started before, it would run what the cache line kept of an earlier build. A test that runs
  another package's binary, or an example, has nothing to wait by, and must not. Once one fails cargo is
  stopped, and what is built by then still runs, so the reds that come together are named together, and one in
  a crate not built yet is named the next time. A program's words come out whole once cargo is over, and what
  libtest says of a test that goes on for long comes out as it says it, with the program's name, so a test
  that never ends is named while the line waits. The run fails if cargo or any program failed, and names them
  on its last lines. Before those it says what a run that got slow is looked at for first: how much cargo
  compiled, with the five crates that were done last and when, and how much processor time the programs took,
  with the ten that took the most. A job calls it as `target-used beside ...`, whose own messages from cargo
  it passes on. `beside-test.py` drives it with a stand-in for cargo.
- **A program that could only pass again is not run.** As one passes, `beside.py` notes beside it
  (`deps/<name>-<hash>.passed`) all it saw: itself, each path of the workspace and of cargo's target folder that it
  opened, listed or asked after, one that was not there among them, each variable it asked its environment for, and
  the arguments it was called with. `looks.c`, loaded into the program, writes those down as it asks libc for them.
  The next call leaves the program out, and names it `Unchanged`, if each of them is as it was: a file by its bytes, a
  folder by its names, and a file cargo built, too large to read each time, by when it was written and how long it is.
  So a program runs whenever cargo built it again, which a change to any crate it is made of does, and whenever a
  fixture it reads is another. A note is always of a test that passed: a cache line keeps only what a run that
  passed leaves, and `target-used sweep` keeps the note as long as the unit whose hash it carries.
  What nobody knows is run: a program that starts another, whose looks nothing writes down, and one the library
  is not loaded into. Three things are not seen, so a test may not
  rest on them: a file of the workspace read by a call to the kernel that passes libc by, the whole environment read
  at once (`env::vars`), and what the machine is, its clock and its processors among it. `cargo test` runs every
  program whatever has passed. `looks-test.py` loads `looks.c` into a program that asks by each way Rust's std has,
  so a std that asks otherwise is told there.

- `vendored.py BEFORE AFTER`, asked by `.forge/workflows/gates.toml`'s `tests` of a landing's parent and the
  landing, prints the arguments with which cargo tests the crates of `vendor/` that differ between the two
  commits and every one built on them, and nothing where none does. Their units are in no cache line for long,
  since `target-used sweep` drops what the landing after leaves unused, so each crate it names is compiled from
  nothing: all seven are 488 units and hold a machine that tests merges for about ten minutes, `quinn` and the
  `quinn-proto` it is built on are 198.
  What it answers of a graph of crates, `vendored-test.py` holds.

## Worktrees

- `worktree-clean.sh` — removes task worktrees whose work is on
  `origin/main`, as ancestors or as one squash commit carrying the same patch;
  dry-run by default, `--yes` to act. It REFUSES a worktree that is dirty,
  carries work `main` lacks, holds no commit of its own, or has live processes
  under it. `worktree-clean-test.py` covers those refusals.
