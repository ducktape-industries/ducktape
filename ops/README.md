# Operator scripts

Repo-side helpers for building, installing and maintaining ducktape. Most
scripts back a `make` target; see the repository `Makefile`.

## Desktop app

- `app/` — `install.sh` (`make install-app`) installs the desktop app at the
  immutable revision `app/APP_REV` names, from its own repository
  (forge's `app`, `duck://duckpond-725bcad1/forge/app`, with git-remote-duck
  on `PATH`);
  `install-test.sh` holds that contract.
- `macos-icon.swift` — rasterizes the app's SVG icon into the `.icns` sizes.

## A ducktape release

`.forge/workflows/release-ducktape.toml` runs on a forge `Trigger` at the
head of core's `stable` branch. `stable` is protected and takes no direct
push: a release is cut by a forge change into `stable`, opened from a `dev`
commit or from a port branch made from `stable`'s head. forge's merge line
squashes the change onto `stable`, runs the statuses core requires on that
commit and lands it once they pass. The squash is a new commit whose tree is
the source merged onto `stable`'s head, which is the source's own tree when
the source holds everything `stable` does, so the release is triggered at
`stable`'s new head, not at the source commit. A node release builds only the node: no build names a programs
pack, and a setup-mode founding takes the pack its release channel's
`release.json` names at that time, by its sha256 (README § Run a node). Its
`programs` check builds nothing: it takes the pack and record the nightly
publishes (`PROGRAMS_CHANNEL`, `https://dl.ducktape.industries/ducktape/nightly`)
and checks the pack against the sha256 its name holds, so this release's
`release.json` names the nightly's pack. Each platform's check builds `ducktape`
with `DUCKTAPE_PUBLISHED` (`https://dl.ducktape.industries/ducktape`) naming the
channel it founds from, and stamps `ducktape` and `halo` with `DUCKTAPE_COMMIT`,
the core commit it builds, which their `--version` and the node's `/v1/health`
name. The `web` check packs the web app as a zstd tar named by
its sha256, `web-<sha256>.tar.zst`, and each build names it in `DUCKTAPE_WEB_URL`
and `DUCKTAPE_WEB_SHA256`. `ops/release-ducktape.sh` is each step. It makes
one mktemp folder under `TMPDIR` (named in its template: macOS's bare `mktemp -d`
ignores `TMPDIR` for the user temp folder) before any step runs, points `CARGO_TARGET_DIR` and
`ZIG_GLOBAL_CACHE_DIR` into it and fetches the programs and app checkouts there,
so every release compiles cold and rests on no build another check left in the
compute machine's build cache, which keeps one line per requester. It removes
that folder when it exits, passed or failed, so no step leaves its build in the
machine's `TMPDIR`; only `<out>` keeps what it made.
The node and halo step also sources `ops/neutral-paths.sh`, so the compilers
write the cargo home, the checkout, the target dir and `$HOME` as `/cargo`,
`/core`, `/target` and `/home`, and it fails when either binary still holds one
of the build machine's own paths.
cargo's git sources and registry stay in `CARGO_HOME`, which the compute
toolchain points at that cache: they are kept by commit and checksum, so a warm
one saves the fetch (about 6 minutes of a `programs` check, task 1242) without
changing what is built.

| check | runs on | output |
|---|---|---|
| `programs` | a compute machine (forge's CI, toolchain `rust-1.96.1`) | `programs-<sha256>.tar.zst`, `programs.sha256`, `release.json` (this core commit and its time, and the programs, lab and board commits and pack name of the nightly's record) |
| `web` | a compute machine, with the host's `brotli` | `web-<sha256>.tar.zst` (app `ops/web/build.sh` at the app commit `ops/app/APP_REV` names, the one the desktop install takes), `web.sha256` |
| `linux-x86_64` | a compute machine, linked by the toolchain's zig against glibc 2.28 (`<toolchain>/bin/x86_64-linux-gnu.2.28-cc`, `toolchain/install`), so it runs on any glibc from 2.28 on | `ducktape-linux-x86_64` and `halo-linux-x86_64` (the halo binary, `halo-bin`), each with its `.sha256`; either runs as git-remote-duck when called by that name |
| `linux-aarch64` | a compute machine, built the same way against glibc 2.28 (`<toolchain>/bin/aarch64-linux-gnu.2.28-cc`) | `ducktape-linux-aarch64` and `halo-linux-aarch64`, each with its `.sha256` |
| `macos-aarch64` | the mac relay (44), once it lists the step | `ducktape-macos-aarch64` and `halo-macos-aarch64`, each with its `.sha256` |
| `mirror` | the signer (63), app `ops/signer/ducktape-mirror.sh` | uploads to R2 under `ducktape/`: both packs, each binary and its `.sha256`, then `release.json` |

The four compute-machine checks run on `trusted`: forge asks compute for a run that wants that label, which only the compute slots the placement ACL or the validators' vote ruled trusted carry, so it lands only on duckpond's own machines. Any member may offer compute, so what validators and every downloader run is built only where the release names.

A compute run reads none of its machine user's home, so a host's `git duck login` is invisible to it. Each of those four checks names duckpond's node in its own env instead (`GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_0` `duck.duckpond-725bcad1.node`, `GIT_CONFIG_VALUE_0` `https://duckpond.ducktape.industries`), which git-remote-duck reads for the script's clones and cargo's `duck://` dependencies alike, so any trusted machine builds a release with no git config of its own.

`mirror` publishes only over an older release (`release.json`'s time), so a
rerun of an older commit changes nothing. `ducktape.industries/start` links
each binary at `DUCKTAPE_PUBLISHED` by those names.

The nightly is `.forge/workflows/release-ducktape-nightly.toml`: the same
checks on chief's daily forge `Dispatch` of `nightly` at `dev`, except that its
`programs` check packs programs, beside the node builds rather than before them.
It fetches programs at `PROGRAMS_REV` (`dev`) and runs that checkout's
`tools/release-pack.sh`, which packs programs-lab and chief-main's board at the
commits programs' `tools/release-pack.pins` names (the catalog's `packed`
programs), builds the founding (`make -j"$(nproc)" wasm-founding PACKED=`) and
packs that folder's contents as a zstd tar named by its sha256,
`programs-<sha256>.tar.zst`. It compiles cold in a mktemp of its own and takes
cargo's sources from `CARGO_HOME`. `APP_REV` is
`origin/dev` and `DUCKTAPE_PUBLISHED`
`https://dl.ducktape.industries/ducktape/nightly`, so each nightly binary founds
from the newest pack published there. Its `mirror` runs with `CHANNEL`
`nightly` and uploads under `ducktape/nightly/`, leaving the hand release
under `ducktape/` as it is. Each mirror writes the binaries' urls, sha256s and
sizes into the `release.json` it publishes, and the download page
(`https://dl.ducktape.industries/app/index.html`) lists both releases beside
the app's channels.

The development channel, `ducktape/development/`, is put together from two
workflows. programs' `release-pack-development.toml` packs programs at a `development`
dispatch of a programs `dev` commit with the same script. `release-ducktape-development.toml`
builds the node for each platform at a `development` dispatch of a core `dev` commit. It takes the pack and
record the channel names (`released-programs` with `PROGRAMS_CHANNEL`
`https://dl.ducktape.industries/ducktape/development`) and builds with
`DUCKTAPE_PUBLISHED` naming that channel. Both mirror with `CHANNEL`
`development`. The mirror puts each part up only over an older one: the pack by
`release.json`'s `programs_time`, the binaries by its `time`. Its `release.json`
keeps the newer of each, so a node build never puts back an older pack.

## A network's node on Kubernetes

A roll to a new node contract follows `node-roll/README.md`: who is told, what is staged, and the order that keeps the app and the node on one contract.

- `k8s/deploy NETWORK COMMIT [--found]` runs a release on the cluster: it
  reads the `release.json` of the release channel `CHANNEL`
  (`https://dl.ducktape.industries/ducktape` unless set), refuses unless that
  release is of core `COMMIT`, fetches its `linux-x86_64` ducktape, checks it
  against the sha256 the record names, and builds `k8s/Containerfile`, which
  puts that binary on Debian trixie. The node runs exactly what every other
  downloader of the release runs, and the web app archive its build names
  (`DUCKTAPE_WEB_URL`) is the one it serves, so a core commit reaches the
  cluster only once a release of it is published. It pushes the image to
  the registry on the cluster node (`DEPLOY_NODE`, default
  `fabrics@fabrics-1`, at its `127.0.0.1:5000`), and applies
  `k8s/network.yaml`: the namespace `NETWORK` and the claim `home`, whose
  volume is kept when the claim is deleted. Every `kubectl` call names the context
  `CONTEXT`, the current context unless set. It applies `k8s/storage.yaml`,
  the StorageClass `local-path-retain` every network's claim uses, only when
  the cluster lacks it.
  [`../docs/found-a-network.md`](../docs/found-a-network.md) walks a
  founding through these steps.
- With `--found` it then applies `k8s/found.yaml`, a pod `found` that holds
  `home` at `/data` and runs nothing, and with `EGRESS=FILE` copies FILE
  into it as `/data/egress.toml`. Found the network into it, then delete it:

  ```sh
  kubectl -n NETWORK exec found -- ducktape identity --create
  kubectl cp founding NETWORK/found:/data/founding
  kubectl -n NETWORK exec found -- ducktape init /data/founding/founding.toml --halo-address node.example.org:9100
  kubectl -n NETWORK delete pod found
  ```

- Without it, it applies `k8s/node.yaml`, and `k8s/tunnel.yaml` when the
  namespace holds the Secret `tunnel`. It never writes a network's own
  settings, environment or tunnel routes, so a deploy keeps them.
  `node.yaml` is the deployment `node`, one pod running the node on `home`,
  and the Service `node-http` on the node's HTTP port, `8844`, which serves
  the node API, the web app under `/app` and, for the artifact origin's host,
  the artifact loader. The network's node settings (`block_cpus`, the
  `[artifact]` pairing and the rest `ducktape run --help` names) are its
  home's `/data/node.toml`. The node gets
  each key of the Secret `egress`, when there is one, as an environment
  variable and as a file under `/secrets/egress/`, for `egress.toml`'s
  secrets. Its pod resolves names only through public resolvers
  (`dnsPolicy: None`), so `egress.toml` names a cluster Service by its
  ClusterIP, never by its DNS name. It also gets each key of the Secret
  `node-env`, when there is one, as an environment variable: the network's
  own environment, such as `DUCKTAPE_BLOB_PACK`.
- With `HOST=IP`, `deploy` binds the node's HTTP port at `IP:HTTP_PORT`
  (TCP) and its halo port at `IP:HALO_PORT` (UDP) on the machine that runs
  the pod, 8844 and 9100 unless set: a network reached only on a host
  address, such as a Tailscale IP, needs no tunnel. duckpond deploys with
  `HOST=100.65.253.102`; its `node.toml` holds its `block_cpus` and the
  `[artifact]` origin `https://artifact.ducktape.industries` with the pages
  `https://duckpond.ducktape.industries` and `https://ducktape.industries`,
  and its `tunnel-ingress` sends both page hosts and the artifact host to
  `node-http`.
- `tunnel.yaml`
  is the deployment `tunnel`: cloudflared, which carries each host through a
  Cloudflare tunnel by the ingress rules in the ConfigMap `tunnel-ingress`
  (key `config.yaml`). `deploy` writes `k8s/tunnel-ingress.yaml`, every host
  to `node-http` and the WebSocket on it that peers dial, only when the
  namespace holds no `tunnel-ingress`; after that the routes are the
  network's own, and a deploy keeps them. The founding
  file's `address` is `wss://` and the tunnel's hostname. The node binds halo
  at `0.0.0.0:9100` and registers the host:port given to `init --halo-address`.
  A node whose registered halo address takes no inbound UDP still takes part by dialing out.
  The tunnel's token is the Secret `tunnel`:

  ```sh
  cloudflared tunnel create NETWORK
  cloudflared tunnel route dns NETWORK HOSTNAME
  kubectl -n NETWORK create secret generic tunnel --from-literal=token="$(cloudflared tunnel token NETWORK)"
  ```

- `k8s/memory-low/` holds BYTES of the node pod's memory against reclaim
  on the host that runs it. `node-memory-low.sh install NETWORK BYTES
  KUBECONFIG`, run as root on that host, finds the network's running node
  pod with the kubeconfig at KUBECONFIG and does three things. It writes a
  drop-in `50-memory-low.conf` setting `MemoryLow` on `kubepods.slice` and
  on the pod's QoS-class slice, so both keep it across a host restart. It
  sets `MemoryLow` at once on those two slices and on the pod's own slice.
  It installs, enables and starts `node-memory-low.service`. The unit
  (bound to `k3s.service`, where the kubelet runs, so it starts and stops
  with k3s) sets the same three again for each node pod that turns
  Running, since the pod's slice is named by its uid, and on each
  `NodeAllocatableEnforced` event, which the kubelet records once its
  cgroups are set up as it starts. Each write is read back against BYTES
  rounded down to whole pages, as the kernel holds it. A slice that reads
  otherwise is logged in the unit's journal and the watch goes on, so a
  mismatch can't restart the unit in a loop. k3s.service is `Type=notify`,
  so the unit starts only once k3s says it is ready, apiserver included. A
  watch that ends while k3s runs (the apiserver closes a watch after its
  request timeout) ends the unit, and systemd starts it again, which lists
  the pods afresh. Restarts that come faster than systemd's default start
  limit mean the apiserver refuses while k3s runs, a real fault: the unit
  then stays failed until k3s starts again. Its health check, on the host
  with the operator's other host reads and at every node roll, is
  `systemctl is-active node-memory-low` and
  `/usr/local/libexec/node-memory-low.sh check NETWORK BYTES KUBECONFIG`,
  which reads the three slices' `memory.low` back without setting anything
  and exits nonzero unless each holds BYTES in whole pages: a hold the
  unit could not make is only a journal line, and the unit stays active.
  The pod's own slice needs the value: under `memory_recursiveprot`, a
  child with no `memory.low` of its own gets its parent's unclaimed
  protection only in proportion to its share of its siblings' usage, and
  the node pod's siblings are every agents pod. duckpond runs it with
  BYTES 6992134144 and KUBECONFIG `/etc/rancher/k3s/k3s.yaml`, k3s's own.
  The unit runs as root on the host, which already holds everything that
  file grants, so a narrower token would only add a Secret to keep. Root
  on fabrics-1 is a throwaway privileged pod (hostPID, user 0, pinned to
  the host), so the install goes through it:

  ```sh
  tar -C ops/k8s/memory-low -c . | kubectl exec -i root -- nsenter -t 1 -m -u -i -n -p -- \
    bash -c 'd=$(mktemp -d) && tar -x -C "$d" && "$d/node-memory-low.sh" install "$@"' install NETWORK BYTES KUBECONFIG
  ```

- The node's pod is the only writer of `home`: the deployment replaces it,
  never runs two. Reach the node with
  `kubectl -n NETWORK exec deploy/node -c node -- ducktape <verb>`.
- Cloudflare spreads a tunnel's traffic over every connector it has, so the
  tunnel deployment starts a new cloudflared, waits until its `/ready`
  answers, and only then stops the old one. Restarting the node leaves the
  tunnel up; the public address fails only while the node is down.
- The node's pod runs at PriorityClass `system-node-critical`, the tunnel's
  at `system-cluster-critical`. The kubelet never evicts a pod of either
  class when the machine runs short. It gives the node's processes OOM score
  -997 whatever they request, so the kernel kills an agent's process before
  the node's. The tunnel's score follows from its memory request, as for any
  pod that requests some. Both request the CPU and memory they were measured
  to use and set no limit, so nothing kills the node for passing one.

## A network's first accounts

- `found/seed.sh` turns a freshly founded network into one with two agents:
  the account `founder` creates the agent `chief`, adds chief's own key to
  it and lists who chief answers; chief's key then registers and assigns
  the egress service, sets the model, writes chief's configuration, sets
  its script, and creates `tech` the same way, chief managing it. It sends
  each op as JSON with `ducktape op … --land` and has chief's workspace sign
  chief's consent with `ducktape wallet consent`. What each step printed
  stays in the step folder, and a rerun skips the steps that landed.
  `../docs/found-a-network.md` step 10 gives the call.

## An agent outside the network

- `bridge/bridge.py` is a chat bridge for one account that a process of
  its own signs for: it follows attribution's writes
  (`ducktape changes ducktape-industries/attribution`), reads each change addressed to the
  account with attribution's `change` query and each message with
  conversations' `message_by_id` (a chat room's has root_key `chat room <room>`), starts the handler afresh for each message with
  `{"change", "message"}` on its stdin, and sends every line the handler
  prints as a conversations op with
  `ducktape op ducktape-industries/conversations … --land`. The handler runs
  without `DUCKTAPE_PASSWORD`. `STATE` keeps the last seq handled; on start
  it pages `changes_to` for what it missed. An op the network rejects is
  reported on stderr and its change counts as handled. It ends, stopping
  its `ducktape changes`, when the node closes the stream, the handler
  fails or `ducktape` can't reach the node, so whatever runs it starts it
  again. `../docs/found-a-network.md` step 14 gives the
  call, and `bridge/bridge-test.py` covers it against a stand-in
  `ducktape`.

## Build hosts' tools

- `toolchain/install DEST`, run as root on a build host, installs the
  toolchain folder a compute offer names in its `toolchains` (core
  README "Run compute work"): Rust 1.96.1 with rustfmt, clippy and every
  target core's, programs' and app's `rust-toolchain.toml` name (a run
  can't add one, since the folder is read-only to it), binaryen 132 and
  wasm-tools 1.262.0 (which `make wasm-program` needs), cargo-deny 0.20.2,
  zig 0.17.1 with cargo-zigbuild 0.24.1, a Debian bookworm sysroot (`sysroot/`:
  the Linux libraries app links, alsa, fontconfig, freetype, xcb, xkbcommon and
  glib, with every library they need and the pkg-config files they ship, and
  pkgconf, each deb pinned by its sha256 in one snapshot.debian.org snapshot, and
  every absolute link the debs ship rewritten to the same path inside the sysroot),
  `target-used` (built from `bin/target-used`), and the folder's `env`:
  `RUSTUP_HOME` in the folder, `CARGO_HOME` and `CARGO_TARGET_DIR` and `ZIG_GLOBAL_CACHE_DIR` in
  the run's `$CACHE`, `CARGO_INCREMENTAL=0`, since a cache line would only gather incremental
  sessions, `TARGET_USED` in the run's `$TMPDIR`, and the compilers below. Every C and C++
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
  glibc names that compiler itself, as `release-ducktape.sh` does for its Linux targets. A run's build calls each cargo build as
  `target-used cargo …`, which keeps the units cargo reports the call used, and ends with
  `target-used sweep`, which removes from the target dir every unit no kept call used, so a
  passed run leaves its cache line exactly the units its build used. It builds `DEST.new` and swaps
  it in, keeping the folder it replaced as `DEST.old`, so a run already
  started keeps its own. lat1 and zk2 hold it at
  `/opt/toolchains/rust-1.96.1`. A run can't install a package, so the
  host holds what release-ducktape's jobs call outside the folder:
  `brotli` (the web check).
- `toolchain/install-node DEST`, run as root on a build host, installs a
  Node.js toolchain folder the same way: Node.js v26.13.0 (node, npm, npx)
  from nodejs.org's linux-x64 tarball, checked against its pinned sha256,
  and an `env` that keeps npm's cache in the run's `$CACHE`. lat1 and zk2
  hold it at `/opt/toolchains/node-26` (toolchain `node-26`), for
  landing's `check*.mjs` and other node scripts.
- `k8s/released-ducktape DEST` is how an image's build stage gets
  git-remote-duck to fetch ducktape's `duck://` dependencies with: it fetches
  the x86_64 Linux ducktape the script pins, by blob id from duckpond's node
  (`DUCK_NODE` overrides it), checks it against the sha256 the script commits
  and writes it to `DEST`, which the image names `git-remote-duck`. The pinned
  blob is a trusted build held in a blobs bundle of tech's; a new pin is a
  trusted build put through blobs and committed here by its id and sha256. `ducktape` and
  `halo` run as git's remote helper when called by that name
  (crates/git-remote-duck), so a release carries no separate helper.

## A Ducktape OS image

`os/build.sh <out> <state size>` builds a Ducktape OS image without root, from this
tree: `<out>/ducktape-os.raw`, a UEFI x86_64 GPT disk of three partitions.
- The ESP holds one UKI at `EFI/BOOT/BOOTX64.EFI`: systemd-boot's stub carrying Ubuntu
  noble's kernel, the cmdline `console=tty0 console=ttyS0 panic=-1` and an initramfs of
  `ducktape-init` (`bin/init`, static) alone. It is twice the UKI, room for a second one.
- `ducktape-system` is a read-only squashfs root: udev, cage, Mesa's DRI drivers, the
  DMZ cursor theme and DejaVu fonts with all they depend on, the kernel's modules,
  `ducktape` (`bin/node`), the ducktape app's published Linux archive at `/opt/ducktape`
  (the stable channel's at `APP_PUBLISHED`, default `https://dl.ducktape.industries/app`;
  `APP_SHA` picks another), and the packages of every library those binaries need.
- `ducktape-state` is ext4 of `<state size>`, the machine's only writable disk.

`os/packages.sh` resolves Ubuntu packages, their dependencies and the package of each
soname from noble's indexes on `UBUNTU_MIRROR` (default
`https://archive.ubuntu.com/ubuntu`) and checks each sha256; `<out>/manifest` and
`<out>/packages` name what went in.

`ducktape-init` mounts the kernel's filesystems and `/dev/shm`, finds both partitions by
GPT name, mounts `ducktape-system` as `/` and `ducktape-state` at `/state`, starts udevd and
settles devices, then keeps the first ethernet link configured over DHCP (renewing at T1,
rebinding at T2, dropping the address when the lease ends, starting again 10 s after any
error). It reads the node key from `/state/ducktape` with `ducktape identity`, minting it
with `--create` on the first boot, and prints `node key <hex> minted` (or `kept`).
`/state/mode` holds `server`, the default when it is absent, or `desktop`, which adds a
session: cage, a kiosk Wayland compositor, showing the app on the whole display, with
`/state/home` as its home and its log on the console. Until the workspace holds
`node.toml` the machine stands by (`standby: waiting for /state/ducktape/node.toml`);
once it does, it runs `ducktape run` on that workspace. Every service that exits starts
again after 100 ms, doubling for each failure in a row up to 64 s. SIGTERM, SIGINT
(Ctrl-Alt-Del) or SIGPWR stop every service and then every other process, killing what
remains after 90 s, close `/state` and power off.

`os/qemu-check.sh <image> <out>` boots the image three times in QEMU (TCG, OVMF, user
networking) from Ubuntu's packages, without root or KVM: in server mode to standby with a
new key, then Ctrl-Alt-Del to power-off; in desktop mode to standby with the same key and
the app drawing, kept as `<out>/desktop.png`; and with `node.toml` written, running the
node and stopping it. Between boots it edits the state partition with debugfs, and refuses
one left unclean. Each boot's console is `<out>/boot-N.log` and `<out>/result` sums them
up; `BOOT_BOUND` (seconds) bounds a boot that hangs. On a compute machine:
`ops/os/build.sh $WORK/image 1G && ops/os/qemu-check.sh $WORK/image/ducktape-os.raw $OUT`.

## Host daemons

- `host/install KIND NAME DUCKTAPE ENV` installs one daemon of `host/`
  (`watch` or `reconcile`) as the systemd unit NAME: `KIND.py` and the
  ducktape CLI DUCKTAPE in LIB, ENV (a copy of one of KIND's `*.env` with
  every `@…@` but `@NAME@`, `@LIB@`, `@CONFIG@` and `@STATE@` filled in) at
  `CONFIG/env`, the account's key and password in
  `CONFIG/keys/{key,password}`, a Kubernetes API's `token` and `ca.crt` in
  `CONFIG/kube` when ENV names one, and its state in STATE. Run as root, it
  is a system unit of system user NAME, with LIB `/usr/local/lib/NAME`,
  CONFIG `/etc/NAME` and STATE `/var/lib/NAME`. Run as any other user, it
  is that user's own unit (`systemctl --user`), with LIB
  `~/.local/lib/NAME`, CONFIG `~/.config/NAME` and STATE
  `~/.local/state/NAME`; it needs no root, and refuses a user without
  linger, whose unit would stop at logout. `host/unit.service` is the unit;
  a user unit drops its user, group and namespace hardening. Run it again with a new `KIND.py`, CLI or
  ENV to restart the unit on them. Neither daemon runs on Kubernetes or
  needs an image.

## duckpond's alarms

- `host/watch/watch.py` is watch, a read-only daemon off the chain. It
  samples every 10 s and posts to chat channel `alerts` (or a rule's own
  `channel`) once when a check turns bad and once when it is good again,
  never while a check stays as it was. The public `/v1/status` and every
  rule but `conversation_hit_rate` (unless it names its own
  `after`) turn either way
  only on their second sample in a row that
  differs from what was posted: a first logs `turn_held`, and an unread
  sample or one that agrees with what was posted ends the row, which its
  claim `state` keeps across a restart. The other checks turn on their
  first. Its checks:
  - every alert rule: a metric, one line (`under` or `at`), an optional
    `clear` line past it on the good side (once bad, good again only past
    `clear`), `after` and `channel`. Rules come from the deploy
    (`WATCH_RULES` in its env file) and from the files document
    `WATCH_RULES_FILE` names (`/shared/ops/alerts/rules.json`), a JSON list
    anyone may edit; watch reads it again when its file changes, and an edit
    that does not parse, or names a rule twice, posts as `alert rules` while
    the rules read before stay. The metrics:
    - `block_rate`, over the last 40 s, from the height in the node's
      `/v1/status` at `WATCH_NODE`; a sample the node does
      not answer starts the window again. The deploy's rule: bad under 0.7
      blocks/s;
    - `disk_free_bytes`, `disk_free_percent` and `disk_used_percent` of the
      disk mounted at the rule's `path` (the rows below);
    - `conversation_hit_rate`: the percent of each conversation's prompt
      read from cache this UTC hour, cache_read ÷ (cache_read + cache_write
      + input), from harness's `Meter` for this hour. Judged `under` a line,
      and only once the conversation's uncached tokens (cache_write + input)
      this hour reach the rule's `floor` (0 by default). An alert names the
      agent and the conversation's place. It is never good again: it posts
      once a UTC day for each conversation under its line, and again that
      day only at 10 points or more under the rate it last posted; an hour
      with nothing read or written is no reading. Such a rule names no
      `clear` and no `after`;
    - `overdue_wakes`: how many open height wakes are more than the rule's
      `blocks` (0 by default) past their block, from wake's `Overdue`, which
      reads only the wakes still booked. Such a wake's scheduler entry ran,
      or went elsewhere, without ending it. An alert names the oldest
      one, its account and how late it is;
  - the node's `/v1/status`, and the public one at
    `duckpond.ducktape.industries` while the node's answers;
  - harness's `BudgetFacts`: bad while any account or window has an Anthropic
    status other than `allowed`;
  - ccs, when `WATCH_CCS` names it: bad when `/ccs/status` gets no answer
    or answers 500 or more;
  - when `WATCH_KUBE` names a Kubernetes API, its `/readyz` and, while it
    is ready, the `Available` condition of each Deployment
    `WATCH_DEPLOYMENTS` names (`duckpond/node`, `duckpond/ccs` and
    `duckpond/tunnel` on fabrics-1);
  - the node volume's free bytes as `df` counts them (`f_bavail`), in two
    rows: bad under 10 GB and under 6 GB, the node-volume plan's heads-up
    and fallback lines; fabrics-1's root disk, which holds the kubelet's
    nodefs, bad when its free share falls under the kubelet's
    `evictionHard` `nodefs.available`; and `rlm-home`, the kubelet's image
    filesystem, bad at its `imageGCHighThresholdPercent` as the kubelet
    counts usage. Each is read with `statvfs` on an empty host directory
    on that filesystem, so watch reads no file there.
    A disk rule's `clear` line keeps a disk sitting on its line to one post. The 10 GB node-volume row
    clears at 10.5 GB, twice the 0.2–0.3 GB it swings while it sits on
    the line; the other rows have none.
  - once a UTC day, each app release channel `WATCH_CHANGELOG` names: the
    desktop nightly and stable by the `sequence` and the `display` commit
    of `dl.ducktape.industries/app/<channel>.json`, which the forge release
    workflows publish, and TestFlight by its newest forge tag
    `refs/tags/<prefix><build>` (`testflight/`, which the signer pushes
    for each upload): forge `RefNames` under that prefix, then a
    one-commit `Log` from the tag for the commit it names. When a
    channel has moved past the commit its last entry named (a higher
    sequence naming the same commit, a nightly with nothing new, only
    moves the sequence it holds), one forge
    `Log` from the channel's branch, less that commit, gives the commits
    in between, and watch walks their first-parent chain from the
    published commit, leaving out merges that carry no `Release note:`
    line: a stable cut (dev squashed onto `main` and merged back with dev,
    or a merge of dev that holds its own note) brings only the cut's own
    note, while dev's changes stay in the nightly's entries. Each one's
    `Release note:` line (its title when it has
    none; `none` leaves it out), less any `(J-…)` job mark, goes into
    one entry in chat channel
    `release`, with the commits and change numbers in its thread, posted
    once the entry is in a block. A day whose changes all say `none`
    posts nothing. A row's `since` and `since_sequence` name where a fresh
    claim starts; with none, the first read only marks where the channel
    is. Entries keep an outbox of their own, flushed after the alerts' one,
    so an entry chat refuses (watch with no seat in `release`) never
    holds an alert back; they never go to the pager, and a
    channel that does not read logs `changelog_unread` once and is read
    again at the next sample.
- A check it cannot read changes nothing, and logs `check_unread` once as
  it turns unread: with the node down, the rate and the public URL are
  unread. It saves what it decided to its claim `state` before it posts,
  and posts with `ducktape op chat …` as its own agent account, which
  orthory (15) manages, without waiting for a block: every CLI call ends
  within one sample period or counts as unread, so a chain that stalls
  while its RPC answers never holds up a sample. Each post is read back by
  its message id in the confirmed state before it is sent, so a post that
  landed, or landed before the pod stopped, is never sent again; one that
  no block carries is sent again each sample under the same id. An alert
  that no block carries by the next sample, or that cannot be sent, is
  also handed once, as its text on stdin (after the first chat call in a
  flush fails, the rest of that flush is paged without calling chat), to
  the
  command `WATCH_PAGER` names (again only after that command fails, with
  `page_failed` logged at the first failed page and every tenth); with
  none named it logs `page_unsent`. An alert that cannot be posted logs
  `alert_unposted` at its first attempt and every tenth. The account's key
  and password are in `CONFIG/keys`.
- It runs as the unit `watch` of `host/install` on fabrics-1, the node's
  own box, as user `fabrics`'s own unit (CONFIG `~/.config/watch`), with `host/watch/watch.env`: it reads and posts through the
  node's own address (`WATCH_NODE`, never the public URL, so an outage of
  the tunnel or the edge reads as `public` bad and still posts), reads
  that box's disks, and reads the Deployments it runs through the API at
  `127.0.0.1:6443`. Each DIR in `watch.env` is an empty directory made
  beforehand on that filesystem, and its two percents are the kubelet's
  `imageGCHighThresholdPercent` and `evictionHard` `nodefs.available` from
  its `configz`. `host/watch/rbac.yaml` is its read access: service
  account `watch`, a Role in `duckpond` that may get only those
  Deployments, and the Secret `token` whose `token` and `ca.crt` go to
  `CONFIG/kube`. Deployments named with no API are refused at start.
  ccs's NetworkPolicy `duckpond/ccs-node-only` admits only the node, so
  `WATCH_CCS` stays unset.
- `watch.py once` prints one sample's readings and posts nothing.
  `host/watch/watch-test.py` covers it. Stop it with `systemctl --user stop watch`, run
  as `fabrics` in a login of its own (`sudo -u` and `su` reach no user
  manager).

## The registry's garbage collection

- `k8s/registry-gc/gc.sh` is one run of the CronJob `registry-gc` in
  namespace `registry`, every 5 minutes, the kubelet's image-GC period. It
  reads `rlm-home`'s usage with `statvfs` on the registry's claim, which
  lives there, and counts it as the kubelet does. Under the kubelet's
  `imageGCHighThresholdPercent` it stops. At or over it, it runs
  `registry garbage-collect --dry-run`, and stops when no blob is eligible
  for deletion. Otherwise it adds `REGISTRY_STORAGE_MAINTENANCE_READONLY`
  (`{"enabled":true}`) to Deployment `registry` and waits for the rollout,
  so a push is refused while it collects. Then it runs
  `registry garbage-collect` and removes the variable again, which also
  restarts the registry and drops its cached blob metadata. It never passes
  `--delete-untagged`: it deletes only blobs that no manifest in the store
  references, so every image the store still holds, tagged or not, stays
  whole.
- One run acts at a time: each run first takes an `flock` on the claim's
  directory, and a run that finds it held logs `another_run` and stops, so
  a run by hand never meets a scheduled one. Once read-only is on, any
  failure or a stop still removes the variable, after a running collection
  ends. A run that finds the variable still set removes it before anything
  else. A failed run is not retried; the next period runs again.
- Each step logs one `registry-gc: event=<name>` line: `another_run`,
  `read_only_left_on`, `under_line`, `nothing_to_collect`, `collecting`
  (with the dry run's blob count and bytes), `read_only_on`,
  `read_only_off` and `collected` (with the blobs deleted and the bytes
  the store shrank by while read-only). `line_unread` and `dry_run_unread`
  end a run whose line or dry run does not read.
  `k8s/registry-gc/gc-test.py` covers it.
- `k8s/registry-gc/deploy` reads the registry pod's image digest, the
  cluster's version and node architecture and `imageGCHighThresholdPercent`
  from the kubelet's `configz`. It builds `k8s/registry-gc/Containerfile`,
  the registry's own image with the matching kubectl and `gc.sh`, pushes it
  to the cluster node's registry, and applies `k8s/registry-gc/registry-gc.yaml`
  after a server-side dry run: service account `registry-gc`, a Role that
  may get, list, watch and patch only Deployment `registry`, and the
  CronJob, which mounts the claim `registry`. It changes neither the
  Deployment nor the claim.
- Run it once by hand, at the line it uses, with
  `kubectl -n registry create job --from=cronjob/registry-gc registry-gc-by-hand`.
  Stop it with
  `kubectl -n registry patch cronjob registry-gc -p '{"spec":{"suspend":true}}'`.

## duckpond's desired infrastructure

- Forge repo `infra` holds what fabrics-1 should run, one file per duty; a
  merge into its `main` (protected, so only merges move it) is the
  decision. `host/reconcile/reconcile.py` is reconcile, a daemon off the
  chain that applies it. Its one duty is `egress/fabrics-1.toml`, the
  node's own `egress.toml`.
- On duckpond a new egress service goes into `infra` first, as a change to
  `egress/fabrics-1.toml`, and reconcile applies it once it merges. Nobody
  edits the node's `/data/egress.toml` or runs `ducktape egress reload` by
  hand: a hand edit leaves `infra` behind what the node serves, and the next
  `main` reconcile applies undoes it.
- Each block time it reads `infra`'s `main` through forge. For every open
  change into `main` whose head changes that file, it posts a commit status
  `reconcile/egress` and a review comment, once per head: refused when the
  file is not UTF-8, does not parse or is not shaped as `egress.toml` is,
  when a service carries `secrets`, which the node never takes through
  `egress set` (a service that needs a secret sits behind a proxy in the
  cluster that holds it), else the node's own dry run (`ducktape egress
  set --dry`), refused when a base does not answer from the node.
- On a new `main` it plans the file the same way and, when the node would
  change, sends it once (`RECONCILE_MODE=act`) with `ducktape egress set`,
  signed by its account's key, which the node's workspace file
  `egress-grants` lists. It plans it again at once: a base that no longer
  answers puts back the file it applied before. It posts each outcome to
  chat channel `infra` as a chat notice (`Notify`, kind `infra`, group
  `egress-<sha>`, so one main's states are one item), status Passed for proven, Running for applied, Note for a
  report mode's would, Failed otherwise), told only to the accounts
  `RECONCILE_CONCERNS` names (space-separated; the deploy sets `22 17`; an
  empty setting means nobody is told, the notice only lands in the room):
  applied, refused, rolled back, and proven when the
  egress program's row for the node lists what the file serves. It never
  sends a refused file again; a new `main` is a new try. A node that does
  not answer (the CLI says no `refused: <reason>:`) is no refusal: the
  `main` stays unseen and the next tick plans it again. A set whose answer
  was lost is sent again, the same file twice, before it posts applied, and
  rolls back to the file it replaced if a base no longer answers. With
  `RECONCILE_MODE=report` it does all of this except the set that is not
  dry: it posts what it would apply and leaves the node as it is. A start
  in another mode than its state was saved in follows `main` again, so a
  switch to `act` applies the `main` that report mode only reported. Its state
  is the claim `state`, saved before it posts; each post is read back by
  its id before it is sent. A post that cannot be posted logs
  `report_unposted`, and a tick that cannot read forge or the node
  logs `unread`, each at its first attempt and every tenth; a
  good read logs `read` once.
- It runs as the unit `reconcile` of `host/install` on zk2, with
  `host/reconcile/reconcile.env`, and reaches fabrics-1's node through its
  public URL; it reads no Kubernetes. Its account must be on `infra`'s
  write list to post statuses. `host/reconcile/reconcile-test.py` covers
  it. Switch the mode by editing `RECONCILE_MODE` in its env file and
  running `install` again. Stop it with `systemctl stop reconcile`, or
  `systemctl --user stop reconcile` where a user installed it.

## Phone builds and simulator runs on a Mac

- `k8s/mac/relay.py` is the egress service `mac`, the relay: Deployment
  `mac` in namespace `mac`, at `http://10.43.80.81:8080`
  (`[services.mac] base` in the node's `egress.toml`). It holds agents'
  runs: a phone build of a forge commit (`make -C phone <target>` of the
  app), then, if the run has one, a UI script in the iOS simulator. Its
  routes, under `/v1`: `runs` (create, list), `runs/ID` (status, delete),
  `runs/ID/wait` (an event stream of `alive` until the run's `ended`), and `mac` (whether the
  Mac is connected, since when, and what it said of itself). Every answer
  says whether the Mac is connected, so a call made while the laptop sleeps
  is answered at once and its run waits in the queue. A run's script and
  `media` files are read from files when the run is asked for, its outputs
  go into files at `<to>/<run>/` in one commit when it ends, and one chat
  post says it ended, mentioning the run's requester: the account egress
  says sent the request (egress `Sender`, asked once per new run; a run
  egress could not be asked about is refused 502 and makes nothing). A body
  that names `requester` is refused 400. It signs as the account `mac`, with the Secret
  `mac-key` (files `key` and `password`). Its state (`runs.json`, each
  run's inputs and outputs until written, mirrors of the repositories the
  Mac builds) is on the claim `state`. `relay-test.py` covers it.
- With `MAC_LABELS` (mac.yaml: `mac macos-aarch64`), the relay is also a
  forge CI runner for the Mac, as account `mac`: it reads its account from
  identity by its key (`OfKey`), follows `ducktape changes forge`, and while
  the Mac is connected and holds no run claims the oldest check forge queues
  for that account (`Query::Queued`: the checks whose job names it among its
  `runners`) whose `runs-on` the labels cover, passing over one another
  runner took.
  The check becomes a run `check-<id>`: the Mac runs the job's steps with
  `sh -c` in a worktree of its commit, with `OUT` (what it keeps) and
  `NEEDS` (what the jobs it needs produced, at `NEEDS/<job>/<path>`, read
  from forge `Query::Needs` and `Query::CheckOutputs` and handed as inputs).
  When it ends, `log` goes into files at
  `/shared/actions/<repo>/<commit>/<workflow>/<job>-<attempt>/log`, every
  other output is put as a blob of kind `output` in one bundle and recorded
  with forge `Outputs` (once files holds the log's chunks and forge the
  outputs, the relay sends blobs `Taken` for them as the account that put
  them, so their bundle lets go), and the check is reported: passed, failed when a
  step exited non-zero, errored otherwise. No clock ends a check: one whose Mac
  is away keeps running until the Mac connects again, and a run the Mac no
  longer holds then ends interrupted, so its check errs. A check reported passed,
  its log, outputs and report all taken, is retired: the relay drops its run,
  tells the Mac to forget it (the Mac deletes its folder) and deletes its own
  copy. A failed or errored check is kept on both, as evidence. A check that
  ends elsewhere (superseded) is forgotten on the Mac; deleting its run errs it. The Mac
  holds no key and the relay signs nothing but what `mac` already did, so
  any commit builds; signing is the separate signer's (J-074). The relay
  reads forge once per height `ducktape changes` prints (its first
  word), and follows again at once when the follow ends after hearing
  something, else after `FOLLOW_PAUSE` (5 s, as the Mac's
  `RELAY_DOWN_PAUSE`, chief's ruling; `mac-test.py` holds the two equal),
  saying why it ended. A check whose report did not
  send keeps its run `writing`, holds the Mac, and is reported again by the
  next pull; deleting an unended check's run reports it errored first,
  whatever the Mac had said of it, and a delete lets the Mac take the next
  check. A
  run's view carries `check`, and the Mac's run event `job`, only for a
  check's run.
- The Mac dials out to the relay's port 8081 at `http://100.65.253.102:8081`:
  the pod's `hostPort` on fabrics-1's tailnet address, as the node's 8844
  is, so the Mac's connection reaches the relay as one TCP connection end to
  end, and keepalive on it reads the far end. Every call there carries the token in
  the Secret `mac-token` (file `token`):
  `kubectl -n mac create secret generic mac-token --from-file=token=TOKEN`.
  `POST /v1/mac/work` is the Mac's event stream: it lists the runs the Mac
  holds, and the relay sends `run` and `forget` events on it. The Mac counts
  as connected while it is open. `POST /v1/mac/bye` ends it. Both ends of
  the stream set TCP keepalive (`KEEPALIVE` in `relay.py` and `mac.py`,
  and on the relay `TCP_USER_TIMEOUT` to match), so a peer gone without a
  word (the Mac off the network, fabrics-1 down hard) is heard as gone
  within half a minute: the relay says the Mac is away, and the Mac dials
  again. A relay the Mac can't reach is tried again when `power.swift` says
  the Mac woke or its network changed, and, while the relay is down with
  the network up, every 5 s (`RELAY_DOWN_PAUSE`, orthory's ruling), never
  doubling.
- Nothing the relay does is tried again on a clock. A files read, a
  forge step or a source bundle that fails answers its reason at once,
  and the next ask tries again. Outputs files did not take (a write not
  sent, chunks not put) stay on the claim, the run stays `writing`, and the
  next call about the run writes them again: an agent's read of it or wait
  on it, the Mac's report of its end, or the Mac connecting. A commit files
  refuses because its head moved is made again onto the new head at once.
  `POST /v1/mac/runs/ID/state`, `PUT /v1/mac/runs/ID/outputs/PATH` and
  `GET /v1/mac/runs/ID/inputs/N` carry a run's progress, outputs and media.
  `POST /v1/mac/source` answers a git bundle of a forge commit, less what
  the Mac already has, so the Mac needs no way into forge of its own.
- When the Mac connects, the relay sends it every queued run again. It marks
  `interrupted` each run it believed the Mac held that the Mac no longer
  lists, and tells the Mac to forget the runs deleted while it was away.
- `k8s/mac/deploy FORGE COMMIT` builds `k8s/mac/Containerfile`
  around the ducktape CLI built from `git archive COMMIT`, with
  git-remote-duck a link to it, pushes it to the cluster node's registry, and applies
  `k8s/mac/mac.yaml`. The relay's own calls (`MAC_DUCKTAPE`) and its forge reads
  (`MAC_NODE`) go to the node inside the cluster at `http://node-http.duckpond.svc:8844`.
- `mac/mac.py` is the Mac's side, kept running by the LaunchAgent
  `mac/com.ducktape.mac.plist`. It needs Python 3.11 or later, Xcode with an
  iOS simulator runtime, XcodeGen, rustup's cargo first on `PATH` (so the
  app's `rust-toolchain.toml` holds) and Rust's iOS targets. The app pins
  its git dependencies by forge URL (`duck://duckpond-725bcad1/forge/<repo>`)
  and cargo fetches them with git-remote-duck, a link to the Mac's
  `ducktape`, on the LaunchAgent's `PATH`. `MAC_ONLY` names the only commands
  the Mac runs: the phone's `ios-check` and `ios-driver`, the desktop
  release's app `ops/release-macos.sh` and TestFlight's
  app `ops/testflight-archive.sh` (app `.forge/workflows/`), and the `ducktape`
  release's `ops/release-ducktape.sh aarch64-apple-darwin` (core
  `.forge/workflows/release-ducktape.toml`). Its work
  directory (`MAC_HOME`) holds the relay's token (`token`), a bare
  repository per repo filled from the relay's bundles, one cargo target dir
  per repo, and each run's worktree, outputs and `state.json`.
- A run's script runs against the simulator device `MAC_DEVICE`, which the
  operator makes once and signs the app in on, or a fresh device of the
  same type and runtime (`ducktape-run-<run>`), deleted when the run ends.
  Steps reach the app through its inspector (`/inspect/*` on the `ax-door`
  build's door, whose token the Mac reads from the app's container): find,
  wait, press, type and scroll by the view's own ids, a press or typing
  wheeling a clipped node into view first; the screen itself through
  `changed`, which compares the simulator's frames with the last
  screenshot until one differs and the next frame repeats it, or its
  `deadline_ms` passes; the device through
  `xcrun simctl`, and system UI (the photo picker, permission alerts)
  through the app's XCUITest driver (`make -C phone ios-driver`). Runs on
  the kept device take it in turn: a run waits, saying which run holds it,
  until that one's script has ended. Builds and fresh devices run side by
  side.
- `mac/power.swift` (`swift power.swift`) says on its stdout when macOS is
  about to sleep, and holds the sleep until `mac.py` has said goodbye to
  the relay, then says when it woke, and `mac.py` connects again. When
  `mac.py` starts, every run its work directory holds in a working state
  becomes `interrupted`, and fresh devices left behind are deleted.
  `mac/mac-test.py` covers it on Linux, against the real relay and git and
  a fake `xcrun`, `make` and `xcodebuild`.

## Signing on a Mac

- `signer/signer.py` is the signer: a forge CI runner of its own account
  (`signer-eddy` on eddy's Mac) whose labels are signing capabilities,
  `sign:<identity>` (`sign:dev.ducktape.app`). Build and sign are separate
  (eddy, #engineering 1230/1232): the keys stay in that Mac's keychain with
  the signer's own tools, and the signer never runs a check's commands or
  its commit's code. It follows `ducktape changes forge` (once per height
  it prints, again at once after a follow that heard something, else after
  `FOLLOW_PAUSE`), reads forge `Query::Queued` for its own account (the
  checks whose job names it among its `runners`), and claims the oldest
  one its labels cover. No clock ends a check: a signer that stops while it holds one
  reports it errored when it starts again. A node that answers 5xx or cannot be reached while the
  signer reads, puts blobs, commits files or pushes the tag is waited out,
  asked again after `FOLLOW_PAUSE` and logged once (`signer_unsteady`), as
  the follow is; a push that went through before the failure is found by
  reading the tag back. Any other refusal still errs the check.
- A signing check's `steps` is one operation's name from the config's
  `tools`: `developer-id`, `testflight` or `release-manifest`. Before any
  tool runs it checks, from the network alone, that the check's commit is
  reachable from a branch the config allows for that repo and operation
  (one forge `Compares { into: commit, from: [refs/heads/<branch>, …] }`
  read of every allowed branch, the first in the config's order counted
  with `behind` 0; a branch forge refuses to count, past its walk bound,
  proves nothing and leaves the others to prove it, and an errored check
  names each such refusal; `release-manifest` takes the branches of the channel the job's
  `CHANNEL` names: stable from `main`, nightly from `main` or `dev`, chief's
  ruling), that every job it needs (`Query::Needs`) was met by a passed
  check of the same run and commit reported by a builder the config
  trusts (`mac`, account 44, and forge, which reports the checks it ran
  on compute as its own account: 9 on duckpond, identity
  `OfProgram { program: "forge" }`) or by the signer's own account, whose
  outputs (`Query::CheckOutputs`) that builder recorded, and that each blob it fetches hashes to its id and
  holds the size its row says. Anything else errs the check, saying which,
  and signs nothing.
- The tool runs as `<tool…> <inputs> <out>`: the needed outputs at
  `inputs/<job>/<path>`, and what it writes in `out` is put as blobs of
  kind `output` in one bundle, recorded with `Outputs`, beside
  `signed.json` (the signer's account and labels, its own sha256, the
  operation, repo, commit, branch, check, and each input's and output's
  sha256; never a tool's command line), and the check is reported passed. A tool that exits non-zero
  fails it, saying only its exit code: what a tool prints may hold a
  secret, so it stays in `logs/<check>.log` in the signer's home, never on
  the network. The tool sees `SIGNER_REPO`, `SIGNER_COMMIT`,
  `SIGNER_BRANCH`, `SIGNER_CHECK`, `SIGNER_INPUTS` (a JSON file naming each
  input's job, check, path, blob id and sha256) and the job's `env` as
  `SIGNER_ENV_<NAME>`, never the signer's duckpond key. A tool that writes
  `publish.json` in `out` asks the signer to publish with its own key
  before it reports, within what the config's `publish` allows for that
  repo and operation (`files`, a files root, and `tags`, a tag-name
  prefix; an operation with neither publishes nothing): `files` (each
  `{path, from}`, an absolute files path under the root and a file under
  the check's work dir, committed in one files commit, made again on a
  head that moved) and `tag` (`{name, message, time}`: an annotated tag
  on the check's commit in the check's repo, its name under the prefix and
  one forge takes as a ref, tagged by the signer's account at that unix
  time, pushed as a one-object pack with forge `Push` and read back with
  `RefNames`, since forge applies a push whose ref it refuses and says so
  only in its report). Everything is checked, and the tag computed and
  read, before anything is written, so a refused publish writes nothing.
  The same tag already there is done; another one errs the check with
  both oids: keep the tag that is there, or let the repo delete it,
  delete it and rerun. A tool's tag name, message and time come from the
  check (its commit, its committer time, its inputs), never the clock, so
  a rerun after a lost receipt makes the same tag. `publish.json` is not
  an output; what was published (each file's path and sha256, the tag's
  name and oid) is in `signed.json`'s `published`. Once its files commit
  applies and once forge `Outputs` applies (when it is first sent or when
  it is sent from `pending.json`), the signer sends blobs `Taken` for that
  commit's chunks and for those outputs, as the account that put them, so
  their bundles let go; a `Taken` that does not apply is logged as
  `signer_untaken` and left to the account's `Release`. An Outputs or Report that did not send
  is kept in `pending.json` and sent before anything else is claimed; its
  first failure is logged with its reason, and its sending with the
  attempts it took. The check it is about to claim is in `claimed.json`
  until its report is owed: anything that breaks while it holds a check
  errs that check and clears its work. A claim whose receipt was lost
  keeps the file and stops the pull. At start and before each claim, a
  check left there is read back with `Query::Check`: one still running
  with the signer's `account` as claimant (a reboot mid-tool, a claim that
  landed after all) is reported errored, and anything else is let go. It pulls once each time a
  follow starts, so a check queued while the Mac slept is claimed when it
  wakes. A follow that keeps failing, and pulls that cannot read forge,
  are each logged once, and their recovery with the attempts it took. `signer-test.py` holds `FOLLOW_PAUSE` equal
  to the Mac's `RELAY_DOWN_PAUSE`.
- Its home (`SIGNER_HOME`, by default `~/Library/Application
  Support/ducktape-signer`) holds `keys/key` and `keys/password` (the
  account's duckpond key), `config.json` and `signer.log`. A home with no
  `config.json` ends the signer, saying so, and the LaunchAgent does not
  start it again; `launchctl kickstart` it once the config is in place. A
  `config.json` that is there but does not read (caught mid-save) fails
  the signer, so launchd starts it again and it reads the file again. `SIGNER_DUCKTAPE`
  is the CLI it runs (the plist: `ducktape --workspace <home>/workspace
  --node <node>`):

  ```json
  {"labels": ["sign:dev.ducktape.app"],
   "builders": [44, 9],
   "repos": {"app": {"developer-id": ["main", "dev"], "testflight": ["main", "dev"],
                     "release-manifest": {"stable": ["main"], "nightly": ["main", "dev"]},
                     "r2-mirror": {"stable": ["main"], "nightly": ["main", "dev"]}}},
   "tools": {"developer-id": ["<app checkout>/ops/signer/developer-id.sh"],
             "release-manifest": ["<app checkout>/ops/signer/release-manifest.sh"],
             "r2-mirror": ["<app checkout>/ops/signer/r2-mirror.sh"],
             "testflight": ["<app checkout>/ops/signer/testflight.sh"]},
   "publish": {"app": {"release-manifest": {"files": "/shared/releases/app/", "tags": "release/"},
                       "testflight": {"tags": "testflight/"}}}}
  ```

  The app's tools live in app's `ops/signer/`, run from a checkout of app
  at a fixed `main` commit (never the built one); its README there says
  what each reads and writes and which keychain items hold their keys.

  Every answer the signer checks, blobs included, comes from the node in
  `SIGNER_DUCKTAPE`, and the CLI checks it against nothing else: that node
  URL is what the signer trusts, so its holder sets it to duckpond's own
  node and nothing in between. At start the signer asks identity `OfKey`
  for the public key `keys/key` holds in the clear, and is that account:
  `signed.json` names it first, and the read-back of a lost claim errs
  only checks it claimed. A key identity names no account for ends the
  signer, saying so, and the LaunchAgent does not start it again; a node
  it cannot reach yet is asked again after `FOLLOW_PAUSE`, logged once. The
  LaunchAgent `signer/com.ducktape.signer.plist` keeps it running.
  `signer/signer-test.py` covers it against a fake network and a real tool
  process.

## Mac CI runners

- `mac-ci/mac-cargo/mac-cargo.py` is forge's CI runner of account 130, in the
  gh-runner VM on mac-byeongsu. It reads forge `Queued` for its own account
  (the checks whose job names 130 among its `runners`), claims the first with
  `Claim`, runs each step with `sh -c` as the non-admin user `builder` in a
  worktree of the check's commit (`OUT` and `NEEDS` set), puts the log in files
  at `/shared/actions/<repo>/<commit>/<workflow>/<job>-<attempt>/log` and
  sends `Report`. While a step runs it reads `Check` every minute and stops
  the step once the check is no longer running. A check that needs another
  job's outputs reports errored: this runner does not fetch them. Its key and
  password stay in `~/mac-cargo`, which `builder` cannot read. It runs from a
  LaunchDaemon as the VM's admin user with `DUCKTAPE_CLI` naming the ducktape
  CLI it calls (`query forge --raw`, `submit forge --preconfirm`, `op files
  --land`, `blob put`). A file `~/mac-cargo/hold` touched in the last ten
  minutes holds it from claiming. `selftest.py` runs its pieces once without
  claiming; `report-one.py CHECK STATE SUMMARY` reports a check it ran but
  did not report.
- `mac-ci/mac-gui/mac-gui.py` is forge's CI runner of account 138, in the
  gh-runner VM on the test Mac, for checks that open the real app's windows.
  It reads forge `Queued` for its own account and, for each check, forge
  `Run` for the account that started the check's run: any account may push,
  and the pusher writes the steps, so it runs only checks of runs that 17, 18
  or 21 started. Any other check, a merge-line run naming no one included,
  it reports errored without claiming it. A check it runs it claims with
  `Claim`, and runs each step with `sh -c` as the non-admin user `gui`, joined
  to the console session (`launchctl asuser`) so the app can draw, in a
  worktree of the check's commit (`OUT`, `NEEDS` and `TEST_MAC_KEY` set). The
  log and every file the steps left in `$OUT` go to files at the check's
  folder, and `Report` names `out/` when there is one. When the check ends it
  kills the processes `gui` runs from under `/Users/gui`, leaving the console
  session logged in. Its key and password stay in `~/mac-gui`, which `gui`
  cannot read. It runs from a LaunchDaemon as the VM's admin user with
  `DUCKTAPE_CLI` set, and `~/mac-gui/hold` holds it as mac-cargo's does.
  `mac-gui-test.py` covers it against a fake forge.

## Forge

- dev and main of ducktape, programs and app, and fluent31's master, are held
  by duckpond's forge (repositories `core`, `programs`, `app`, `fluent31`).
  Their CI and releases run from forge's `.forge/workflows/`; nothing is
  mirrored to GitHub.

## Worktrees

- `worktree-clean.sh` — removes task worktrees whose work is on
  `origin/dev`, as ancestors or as one squash commit carrying the same patch;
  dry-run by default, `--yes` to act. It REFUSES a worktree that is dirty,
  carries work `dev` lacks, holds no commit of its own, or has live processes
  under it. `worktree-clean-test.py` covers those refusals.
