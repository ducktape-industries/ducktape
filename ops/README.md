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

`.forge/workflows/release-ducktape.toml` runs on an actions `Trigger` at a
core commit. Its `programs` check clones programs at the workflow's
`PROGRAMS_COMMIT`, builds the founding (`make wasm-founding`) and packs
that folder's contents as a zstd tar named by its sha256,
`programs-<sha256>.tar.zst`. Each platform's check then builds `ducktape`
with `DUCKTAPE_PROGRAMS_URL` set to that name under `DUCKTAPE_PUBLISHED`
(`https://dl.ducktape.industries/ducktape`) and `DUCKTAPE_PROGRAMS_SHA256` to
its sha256, so a setup-mode founding downloads exactly that pack (README §
Run a node). The `web` check packs the web app the same way, and each build
names it in `DUCKTAPE_WEB_URL` and `DUCKTAPE_WEB_SHA256`. `ops/release-ducktape.sh` is both steps.

| check | runs on | output |
|---|---|---|
| `programs` | a compute machine (actions-pods, toolchain `rust-1.96.1`) | `programs-<sha256>.tar.zst`, `programs.sha256`, `release.json` (this core commit and its time, the programs commit, the pack's name) |
| `web` | a compute machine, with the host's `brotli` | `web-<sha256>.tar.zst` (app `ops/web/build.sh` at the workflow's `APP_COMMIT`), `web.sha256` |
| `linux-x86_64` | a compute machine | `ducktape-linux-x86_64` and its `.sha256` |
| `linux-aarch64` | a compute machine, cross-linked with the host's Debian `gcc-aarch64-linux-gnu` | `ducktape-linux-aarch64` and its `.sha256` |
| `macos-aarch64` | the mac relay (44), once it lists the step | `ducktape-macos-aarch64` and its `.sha256` |
| `mirror` | the signer (63), app `ops/signer/ducktape-mirror.sh` | uploads to R2 under `ducktape/`: both packs, each binary and its `.sha256`, then `release.json` |

The four compute-machine checks run on `trusted` besides `pods`: actions-pods starts a run on that label through egress `compute-trusted`, whose route takes only offers of the providers duckpond trusts (resources `Selector::Provider`). Any member may offer compute, so what validators and every downloader run is built only where the release names.

`mirror` publishes only over an older release (`release.json`'s time), so a
rerun of an older commit changes nothing. `ducktape.industries/start` links
each binary at `DUCKTAPE_PUBLISHED` by those names.

## A network's node on Kubernetes

A roll to a new node contract follows `node-roll/README.md`: who is told, what is staged, and the order that keeps the app and the node on one contract.

- `k8s/deploy NETWORK COMMIT [--found]` builds `k8s/Containerfile`: its
  first stage builds ducktape from `git archive COMMIT` with Rust 1.96.1 on
  Debian trixie, and the image runs that binary on trixie. Cargo.toml names
  fluent31 on forge, and the build stage fetches it with the pinned
  git-remote-duck (`k8s/git-remote-duck`). A commit from before change 569
  names fluent31 by GitHub's URL; the build stage rewrites that URL to forge
  (`url.duck://duckpond-725bcad1/forge/fluent31.insteadOf`), so those images
  take fluent31 from forge too. It pushes the image to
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
  namespace holds the Secret `tunnel`.
  `node.yaml` is the deployment `node`, one pod running the node on `home`,
  and the Service `node-http` on the node's HTTP port, `8844`. The node gets
  each key of the Secret `egress`, when there is one, as an environment
  variable and as a file under `/secrets/egress/`, for `egress.toml`'s
  secrets. Its pod resolves names only through public resolvers
  (`dnsPolicy: None`), so `egress.toml` names a cluster Service by its
  ClusterIP, never by its DNS name.
- With `HOST=IP`, `deploy` binds the node's HTTP port at `IP:HTTP_PORT`
  (TCP) and its halo port at `IP:HALO_PORT` (UDP) on the machine that runs
  the pod, 8844 and 9100 unless set: a network reached only on a host
  address, such as a Tailscale IP, needs no tunnel. duckpond deploys with
  `HOST=100.65.253.102`.
- `tunnel.yaml`
  is the deployment `tunnel`: cloudflared, which carries `node-http`, and the
  WebSocket on it that peers dial, through a Cloudflare tunnel. The founding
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
  account with attribution's `change` query and each chat message with
  chat's `message_by_id`, starts the handler afresh for each message with
  `{"change", "message"}` on its stdin, and sends every line the handler
  prints as a chat op with `ducktape op chat … --land`. The handler runs
  without `DUCKTAPE_PASSWORD`. `STATE` keeps the last seq handled; on start
  it pages `changes_to` for what it missed. An op the network rejects is
  reported on stderr and its change counts as handled. It ends, stopping
  its `ducktape changes`, when the node closes the stream, the handler
  fails or `ducktape` can't reach the node, so whatever runs it starts it
  again. `../docs/found-a-network.md` step 14 gives the
  call, and `bridge/bridge-test.py` covers it against a stand-in
  `ducktape`.

## Agents' computing on Kubernetes

`k8s/pods/README.md` says what the pods service needs (its namespaces and
ServiceAccount, its own chain account, the egress binding) and how to stand
one up for another network.

- `k8s/pods/deploy NODE_URL FORGE COMMIT` builds `k8s/pods/Containerfile` around
  the ducktape CLI built from `git archive COMMIT` the same way, kubectl and
  git-remote-duck, pushes it to the cluster node's registry, and applies
  `k8s/pods/pods.yaml`: the service `pods` in namespace `pods` at
  `http://10.43.80.80:8080`, and namespace `agents`, where it runs what agents
  ask for; a pod's inputs come from its forge `FORGE` (`duck://NETWORK/forge`) on the
  node inside the cluster at `http://node-http.duckpond.svc:8844`, where the service's own
  calls go too, and `NODE_URL` is the node `deploy` reads the block time from. A network reaches it as the egress service `pods`
  (`[services.pods] base = "http://10.43.80.80:8080"` in the node's
  `egress.toml`); a NetworkPolicy admits only the duckpond node pod, so the
  `ducktape-chain`, `ducktape-program` and `ducktape-request` headers it reads
  are the node's. A call whose `ducktape-request` is not an egress request
  number is refused with 400, since the service asks egress about it.
- `k8s/pods/server.py` is the service, and `server.py fetch` the init
  container that fetches a pod's inputs. Its routes, under `/v1`: `pods`
  (create, list), `pods/NAME` (status, delete), `pods/NAME/logs`,
  `pods/NAME/wait`, `pods/NAME/exec`, `pods/NAME/read`, `pods/NAME/blob`, `pods/NAME/file`, `pods/NAME/push`, `report`, `manifests` (apply,
  delete), `manifests/KIND[/NAME]`, `usage`, and `k8s/PATH`, which passes a
  Kubernetes API call through when PATH is inside namespace `agents`
  (`api/v1/namespaces/agents/...`, `apis/GROUP/VERSION/namespaces/agents/...`)
  and answers Kubernetes' own status and body. It checks what it creates or
  replaces as `manifests` does, and sends a PATCH first as a dry run, checks
  the object it would store, and only then sends it. Every quantity it passes
  on (a pod's resources and scratch sizes, manifests, and `k8s/PATH` writes,
  patches and subresource bodies) reaches Kubernetes as the service's own
  reading in Kubernetes' canonical form, found by the API server's
  `/openapi/v3` schema for the kind Kubernetes will decode the body as; a
  write whose body isn't JSON is refused 415 (an apply-patch+yaml body
  that isn't also JSON is a 400), and one whose operation
  declares no body (a proxy) passes as sent.
  `server-test.py` covers them.
- Build and test workloads run as ordinary Kubernetes Pods with exact Forge inputs.
  Invoke Cargo or a job-specific test script directly through Pod exec.
  The service does not provide a build runner, gate wrapper, queue or cache-slot controller.
  `ops/k8s/pods/README.md` describes Pod execution and the retained desktop runner interface.
- `pods/NAME/wait?every=SECONDS` and an exec that names `every` answer
  `text/event-stream` (either may give `every` as the request header
  `every: SECONDS` instead, as harness's paced streams do; a query's or an
  exec's own `every` is read before the header), which a network hears event by event
  (`Delivery::Events`): an `alive` event each `every` seconds, which moves
  the caller's egress expiry on, then one `ended` event and the end of the
  stream. A stream that sees its pod Pending because the scheduler can't place
  it (`PodScheduled` False, reason `Unschedulable`), a wait's pod or a
  streamed exec's while it waits for its container, sends one `note` event
  `{line}` first, `pod NAME is pending, waiting to be placed: <the
  scheduler's message>`, and goes on waiting. A stream is chunked and ends with its last chunk only once its last
  event is sent, so one the service stops before then (a restart, a crash)
  reaches the node broken (`stream_broken`), never as a whole end; one that
  fails inside ends with `refused` `{status: 500, error}`. A wait ends when the pod's run container ends, the pod fails or is
  deleted, with `{line, exit_code, pod}`; an exec ends with its
  answer, or `refused` with `{status, error}` when the cluster refused it.
  So a build that outlives a request's `wait` still answers. `every` is the
  caller's: only it knows its request's `wait` and the time an event takes
  to reach its chain. A pod that is not there is refused before any stream.
- `pods/NAME/push` `{path, ref, have, container}` packs a commit of the git
  work tree at `path` in the pod for a forge push: `ref` (`HEAD` when left
  out) resolved to its commit, and every object it reaches but the commits
  in `have` and the pod's `refs/remotes` reach, which forge already holds.
  The pack is put as a blob of kind `pack`, and the answer names the
  `commit`, its `parents`, `commits` (how many commits the pack carries:
  the commit and every one under it that forge does not hold), the `pack`
  blob (`null` when forge holds every object), its `size` and `objects`.
  The service pushes nothing: the caller sends forge's
  `Push` with the pack as its own account, so forge's write list decides as
  for any push.
- A push may name a `branch` (its name under `refs/heads/`, like `j-1/x`)
  and `heads`, the items of forge's `RefNames` for the prefix
  `refs/heads/<branch>`, in place of `have`: the item named exactly
  `refs/heads/<branch>` is the branch's head (`old`, `null` for a new
  branch), and what forge holds. Unless `allow_stack` is true it refuses
  (409) a commit whose parent is not that head, or one that would land more
  than one commit forge does not hold yet. The answer adds `branch`, `old`,
  `unchanged` (the branch is at the commit already) and `forge`: `request`,
  the pkt-lines forge's `Push` takes (`<old> <commit> refs/heads/<branch>\0report-status`,
  zeros for a new branch's old, then a flush) as hex, and `pack`, the blob
  as forge's `BlobId` (`{"sha256": hex}`, or `null`): the values forge's
  `Push` takes as they are.
- `report` `{report, push}` reads forge's answer to that `Push` (git's
  report-status, as hex) for the answer of the push it made: 200 `{pushed,
  head, old, objects}` when forge moved the branch, and with `unchanged`
  when the push said the branch was at its commit already, whatever the
  report holds; 409 `forge did not move the branch: <its line>`; 422 when
  forge did not unpack the pack; 400 for bytes that are no git report.
- `pods/NAME/read` `{path, offset, length, container}` reads a file
  straight out of a pod: its `size`, and its bytes from `offset` (0 when
  left out), `length` of them or all the rest, as `text`, or `text_hex`
  where they are not UTF-8, with the `length` read and `eof`. A file that
  is not there answers 404, any other failure to read it 400. A build
  runner (`desktop`) refuses it as it refuses any exec that is not build.sh.
- An exec names its `command` (a list, run as it is) or its `script`
  (shell text, run with `sh -c`), never both.
- An exec that names `inline` (bytes, from 0) and whose stdout and stderr
  together pass it answers `{exit_code, kept: {stdout, stderr}}`, each
  `{path, bytes, lines}`: the service writes both under
  `/tmp/pods-exec/<request>/` in the container that ran the command, for
  `pods/NAME/read`. A streamed exec ends the same way. A build runner and
  `builds` answer whole, and so does output the pod could not keep.
- `pods/NAME/blob` `{path | paths, kind, container}` puts a file the pod
  wrote as a blob of `kind` and answers its `blob` id and `size`; with
  `paths` it puts every one of them in one bundle and answers `blobs`, a
  `{path, blob, size}` for each in the order asked, so a round of programs
  is one call. Both answer the bundle (`bundle`, `put_at`, `held_since`).
- Every retry pause starts at the network's block time, `block_time_ms` of
  `/v1/status` on the node at `NODE_URL`, which the service reads once as it
  starts (it stops, saying why, when that read fails) and hands each fetch
  container as `PODS_BLOCK_MS`. A `Fetcher` made with no `block_ms` (the
  tools repo's warm scripts call it so) reads it from its own node.
- `pods/NAME/blob`, `pods/NAME/file` and `pods/NAME/push` try a step again
  when it lost its connection (kubectl's exec, a blob put, files' head or
  the files commit, which is made again onto files' head as read then): the
  pause doubles from the network's block time, with no last attempt, while the egress
  request that asked is open (`egress` `Request { id }`, the
  `ducktape-request` header). Once it is gone the step is not tried again.
  Any other failure answers at once, and a failure the service did not
  foresee answers 500 with `{"error"}` rather than closing the connection.
  A files commit files refuses because its head moved after it was read
  (`not_found: files minted no snapshot …`, or `stale`) is made again onto
  files' head as read then, with the same pauses while the request is open.
  A commit whose submit the node took but whose wait for its block lost its
  connection is not made again: it answers 502, naming the frame and that
  whether a block carried it is not known.
- `pods/NAME/file` answers only after the block that carries its files
  commit (`ducktape submit --land`): 200 with `{written, size, chunks, base,
  height}`, `height` that block's; files refusing the commit in its block
  answers files' reason (`unauthorized` 403, `not_found` 404,
  `already_exists` and `wrong_state` 409, any other 422); a commit no block
  carried before its anchor aged out answers 502 that it never landed.
- An exec, `blob`, `file` or `push` that reaches a container which has not
  started yet (kubectl's `container not found ("run")`, while the `fetch`
  init container still fetches the pod's inputs, or `does not have a host
  assigned`, while the pod waits for a node; then the container watched is
  the one asked for, else the pod's default container) watches the pod and runs
  once that container runs, while the egress request that asked is open:
  each change the watch hears asks egress again, and once the request is
  gone it answers 502 and runs nothing. A container that ended, or a pod
  that failed, succeeded or was deleted, answers kubectl's failure at once.
- An exec kubectl could not take to the API server (`apiserver not ready`,
  `the server is currently unable to handle the request`, `ServiceUnavailable`,
  a refused connection to it) never reached its container, so it is sent again,
  the pause doubling from the network's block time, while the egress request that asked is
  open; once it is gone the answer is 503 `apiserver unavailable: …` and
  nothing ran. An exec whose own stream was cut while its command ran
  (`websocket: close 1006`) is never run again: it answers 502 `apiserver
  unavailable: …`, saying the command may still be running in the pod. A
  streamed exec ends with either as its `refused` event.
- An exec runs its command once per egress request (the `ducktape-chain`,
  `ducktape-program` and `ducktape-request` headers). A node that restarted
  calls each request still open again, and that call waits for the command
  already running, or answers what it answered once it ended, its exit code
  included, streamed or whole. The service keeps that answer while egress
  says the request is open, asking again whenever an exec starts or ends,
  and forgets it once the request is gone. An answer whose request egress
  does not answer about stays until a later sweep can ask; it holds up no
  other answer. A restart of the service itself
  forgets every answer and ends each open stream with nothing more: the
  command goes on in the pod, but its answer is lost.
- The `run` and `out` containers both mount `/out` and every input at its
  path, so `out` reads, packs and pushes from an input after `run` ended.
- A forge input is a clone of the repository's branches, then a checkout of
  its commit. A commit no branch holds, such as the merge commit forge makes
  for a change, is fetched by its id between the two.
- `server.py fetch` tries a step again when it lost its connection (the
  clone, which starts again from an empty directory, the fetch of a commit
  by its id, a files read, a blob get), with the pause doubling from the network's block time and no last attempt, for as
  long as the pod lives: the request that made the pod was answered when the
  pod was created, so no request bounds it, and deleting the pod ends it. An
  HTTP answer, or any other failure, ends the fetch at once. Each try again
  is a line in the fetch container's log (`pods/NAME/logs?container=fetch&tail=N`)
  with the failure in the fetcher's words, and the pod stays in its init
  phase meanwhile.
- A pod the service makes shares one process namespace among its
  containers (`shareProcessNamespace`): the pod's pause process is PID 1, so
  it reaps every orphaned process, and no container's own process is PID 1,
  so a SIGTERM stops one that does not handle it.
- A pod's inputs and `/out` are generic ephemeral volumes of storage class
  `local-path`, so they sit on the disk that holds the cluster's
  PersistentVolumes, not on the node's root filesystem. Kubernetes creates
  each claim with its pod and deletes it with the pod. Each claim requests 1
  byte, the least the API accepts, because the service knows no input's size
  before the pod fetches it and local-path enforces no size. The kubelet
  measures a local-path claim as the whole disk under it, not the claim's
  own bytes, so `usage` gives no pod's share of that disk. A pod's
  `disk_bytes` is the kubelet's ephemeral-storage figure for it: its
  containers' writable layers, its logs and its emptyDirs. It leaves out
  the pod's inputs and `/out`. A writable layer's bytes are containerd's
  last good measure of it: containerd walks each one every
  `stats_collect_period` (10 s by default) and keeps the old figure when a
  walk fails, which a file removed during the walk makes it do, so a pod
  that keeps creating and removing files can read far below what it holds.
  `disk_read_at` is the oldest of its containers' `rootfs.time`, the moment
  containerd last measured, and null when a container has none or has
  `1970-01-01T00:00:00Z`, the zero time the kubelet sends for a container
  containerd has never measured.
  `volume_disks` holds, once per node, the used and capacity bytes of the
  disk under the pods' inputs and `/out`. `claims` lists every claim with
  its requested bytes, and for one Kubernetes made for a pod's volume its
  `pod` and that pod's `phase` (null once the pod is gone; both null for a
  claim no pod owns). A claim's use shows only in `volume_disks`.
- A `scratch` input (`{"path", "scratch": {"medium": "Memory", "size"}}`)
  is an empty directory in the pod's memory (an `emptyDir` of medium
  `Memory`): nothing is fetched into it, and what is written there never
  reaches the node's disk. Its optional `size` is a Kubernetes quantity
  above 0, such as `48Gi`, whose exponent fits the int32 Kubernetes reads it
  into, and becomes the `emptyDir`'s `sizeLimit`; the service refuses any
  other `size` with a 400. The service reads a quantity as Kubernetes holds
  it: rounded up to a whole nano, and at most 2^63-1. The kubelet mounts the
  directory as a tmpfs of the smallest of that size, the pod's memory limit
  and the node's allocatable memory. A write past it fails with "No space
  left on device", and the pod keeps running. A scratch without a `size` in
  a pod without a memory limit is a tmpfs as large as the node's
  allocatable memory, so filling it can starve the node and get the pod
  evicted. What a pod writes there counts as the pod's memory, but
  `hardcap` counts only requests, so a pod that builds into a scratch
  states a memory request at least its scratch's size. The service still
  creates a pod whose `resources.requests.memory` is smaller than a
  scratch's `size`, and its reply (201, or 200 for the same request again)
  then carries `"warnings"`: one sentence per such scratch, saying the pod
  can be evicted. A scratch without a `size` in a pod with a memory request
  gets one too. A pod-level `resources.limits.memory` bounds the pod's
  memory, scratch included, so a full scratch then fails one write or gets
  one process OOM-killed instead of the pod evicted. Because the kubelet
  sizes each memory scratch to that limit at most, a scratch without a
  `size`, or scratches whose sizes add up to the limit or more, leave the
  pod's processes no memory once full; the reply warns of each, saying the
  processes are OOM-killed. A reply with nothing to warn of has no
  `warnings` field.
- Checks run only when explicitly requested; the pods service does not watch forge queues or choose, start, stop or retry Preview lanes.
- Each line a followed pod (or a build runner) prints that reads
  `ducktape-files <run> <tar> <folder>` (build.sh's `shot` run with `TO`)
  names a tar the run made on that machine: the service reads it in one
  read, puts every file's chunks in one `blob put`, and writes all of them
  under `<folder>` (each at its path in the tar; a path that leaves the
  folder refuses the whole tar) in one files commit as its own account
  (message `pods: <pod> run <run> wrote <folder>`), so a shot round lands in
  one commit with no call per file. An optional `prune-before <YYYYMMDD>`
  suffix asks the same commit to remove sibling directories whose names
  start with a valid calendar date earlier than that cutoff. The destination
  itself, files, symlinks and non-date names stay. The service reads every
  page of siblings at the commit's base snapshot; a stale commit reads them
  again at the new base. An invalid cutoff makes no files line.
  It retries as a report does (a node
  that doesn't answer, a head files moved under it), and that run's end
  notice then ends with ` · shots written: <n> files under <folder> at block
  <h>`, or ` · shots not written: <why>`, and then the notice reads failed
  whatever the run's exit. A line is written once per pod;
  before the service follows a log, the files lines ahead of the newest end
  notice chat holds count as written. It writes what `pods/NAME/file` would
  (any caller may ask that of any pod), so it gives no new power.
- A pod created with a `notify` (a chat channel, and optionally a thread in
  it) gets one chat notice there when it ends (chat `Notify`: kind `pod`,
  group and subject the pod, status passed or failed by the run container's
  exit), for its `requester` alone: the run container's exit code, or why
  fetching its inputs or the pod failed. Before that, the first time the
  scheduler reports it Pending and unplaced (`PodScheduled` False, reason
  `Unschedulable`), it gets one notice there too, status note, detail
  `pending, waiting to be placed: <the scheduler's message>` (id
  `pods-<pod>-pending`, marked said by the annotation
  `ducktape.industries/notified-pending`), so whoever waits on it sees why; the pod
  keeps waiting for room. A pod its requester's `DELETE /v1/pods/NAME`
  ended is posted status note, detail `ended: deleted by its requester`,
  and a wait on it ends with that line: before it sends the delete of a
  pod that hasn't ended, the service marks the pod with the annotation
  `ducktape.industries/deleted-by-requester` holding its uid and the
  time it asks (`<uid> <RFC 3339 UTC second>`), and takes the mark off
  again when Kubernetes refuses the delete. A pod reads so only while
  Kubernetes is deleting it, the mark holds its own uid, and its
  container finished no earlier than the mark's time: a run that ended
  on its own just before reads its exit, and the kubelet's own last
  delete, which moves `deletionTimestamp`, changes nothing.
  While its run container runs, each
  line it prints that reads `ducktape-notify <channel> <text>` is a notice
  for the requester in that channel too, with the pod as its subject and
  `<text>` as its detail, grouped by the run the text names (`<pod>:<run>`
  for `<run> ended: …` and `run <run> lost with pod …`, else the pod), so
  nothing the service posts can pass for a person or a program; a line is
  posted once, under an id from the pod and the sha256 of the channel and
  the text. Before the service follows a running pod's log (on the pod's
  start, or the service's own), one read of that log finds the newest line
  chat holds, asking from the newest line back, and every line up to it
  counts as posted with no ask of its own (`pods_caught_up pod=
  already_posted= asked=`, as for a runner; a log it can't read, or a
  chat ask that fails during the walk, logs `pods_uncaught` with why, and
  each line is asked as it comes). A pod that ends before the service saw it run, or while the
  service was down, has its log read before its end post. Every post, the
  end post too, goes only where its requester may post, as chat decides
  (the channel is not archived, and is open, or the requester owns it or
  is a member; asked of chat before each post): a pod with no requester
  posts nothing. A pod without a `notify` gets none of either. A post the
  node doesn't answer (its room query or its submit fails with a 5xx or a
  dropped connection, or the frame's landing isn't known) is made again,
  the pause doubling from the network's block time with no last attempt
  (`pods_retried` on the first try and each power of two), until the node
  answers; the message id makes a repeat a no-op. A definite answer
  (no channel, archived, members only, not a member, rejected) ends it at
  once. Nothing else posts: `pods/NAME/blob` and
  `pods/NAME/file` answer with their result, so they post nothing.
- Namespace `agents` holds the ResourceQuota `hardcap`, the operator's
  ceiling: `requests.storage` 500Gi, and `requests.cpu` and
  `requests.memory` at the allocatable cpu and memory of the cluster's
  nodes minus what every Running or Pending pod outside `agents` requests
  (its pod-level request where it states one, else its containers' summed),
  cpu in whole millicores and memory in whole Gi, both rounded down.
  `k8s/pods/deploy` reads these from the cluster with `k8s/pods/server.py
  hardcap` and prints the two values before it applies;
  `PODS_KUBECTL="kubectl --context fabrics-1" python3
  ops/k8s/pods/server.py hardcap` prints them without applying. Neither
  lowers `hardcap` below what its `status.used` says agents' pods already
  hold (a cap that raises its hard, or keeps it, still applies): then it prints, for each resource that would drop below,
  every Running or Pending pod in `agents` holding it, largest first, and
  exits 1, so deploy stops before it builds or applies anything. It
  caps what pods are guaranteed, not what they burst to. Kubernetes enforces every quota in a
  namespace, so agents add their own quotas and LimitRanges beside it and
  none exceeds it. The service's
  account holds every built-in namespaced kind in `agents` except Secrets,
  service account tokens, Roles, RoleBindings, NetworkPolicies, Ingresses,
  status and the proxy and port-forward subresources; it only reads
  Endpoints, EndpointSlices and CSIStorageCapacities, and no custom
  resource. The ValidatingAdmissionPolicy `hardcap` refuses it any write of
  `hardcap`, and `agents-pods` refuses every pod in `agents` that runs at a
  priority class other than `agents` (or `latitude-builds` or `builds` with
  nodeSelector `ducktape.industries/builds=latitude`) or mounts or projects a
  service account token. A container that states no cpu or memory gets the
  LimitRange `defaults`: a request of 0 and no limit, so `hardcap` admits
  it. `defaults` sets no default limit, since Kubernetes refuses a
  container limit above the pod-level limit a pod states. The PriorityClass
  `agents` ranks its pods below every other pod on the cluster. Its
  NetworkPolicy `isolated` admits traffic only from inside the namespace and
  lets pods out to public addresses and DNS.
- A pod in `agents` uses at most 50 CPUs; nothing sets it a memory limit.
  When a pod states no pod-level cpu limit, the MutatingAdmissionPolicy
  `agents-pods-cpu` sets its `spec.resources.limits.cpu` to 50 as
  Kubernetes creates it, and Kubernetes then sets its pod-level cpu request
  to what its containers request together: 0 when they state none, so
  `hardcap` admits it as before. The kubelet holds the whole pod to 50 CPUs.
  `agents-pods` refuses a pod whose pod-level cpu limit, or any container's,
  is above 50. A pod that states its own pod-level cpu limit keeps it, and
  Kubernetes sets its pod-level cpu request to that limit when neither the
  pod nor its containers state one. Both policies act on every pod created
  in `agents`, whether the service, a manifest or a controller creates it;
  a pod already running keeps the spec it started with.
- A pod in `agents` labelled `ducktape.industries/program=actions-pods` runs on
  the Latitude build VMs. The MutatingAdmissionPolicy `latitude-builds-ci`
  gives it class `latitude-builds`, the nodeSelector and toleration
  `ducktape.industries/builds=latitude`, and turns a memory-backed emptyDir
  into one on disk; `agents-pods` refuses one placed otherwise.
- A pod in `agents` with nodeSelector `ducktape.industries/builds=latitude`
  reserves no CPU or memory. The ValidatingAdmissionPolicy
  `latitude-requests` refuses one whose pod-level cpu or memory request, or
  any container's or init container's, is above 0, both when the pod is
  created and when `pods/resize` changes a running one. Kubernetes copies a
  limit stated without a request into the request, so a Latitude pod that
  states only a limit is refused too. A request of 0, which `defaults` gives
  every container that states none, is admitted. It reads the nodeSelector
  after `latitude-builds-ci` has set it, so an actions-pods pod is checked
  too; a pod without that nodeSelector is not.
- The service signs blob puts, files commits and chat posts as the program
  account `pods`, whose key and password are the Secret `blob-key` (files
  `key` and `password`) in namespace `pods`:

  ```sh
  kubectl -n pods create secret generic blob-key --from-file=key=KEY --from-file=password=PASSWORD
  ```

- `toolchain/install DEST`, run as root on a build host, installs the
  toolchain folder a compute machine names in `[machine] toolchains` (core
  README "Run compute work"): Rust 1.96.1 with rustfmt, clippy and every
  target core's, programs' and app's `rust-toolchain.toml` name (a run
  can't add one, since the folder is read-only to it), binaryen 132 and
  wasm-tools 1.262.0 (which `make wasm-program` needs), cargo-deny 0.20.2,
  and the folder's `env`: `RUSTUP_HOME` in the folder, `CARGO_HOME` and
  `CARGO_TARGET_DIR` in the run's `$CACHE`, and `CARGO_INCREMENTAL=0`,
  since a cache line would only gather incremental sessions. It builds `DEST.new` and swaps
  it in, keeping the folder it replaced as `DEST.old`, so a run already
  started keeps its own. lat1 and zk2 hold it at
  `/opt/toolchains/rust-1.96.1`. A run can't install a package, so the
  host holds what release-ducktape's jobs call outside the folder:
  `brotli`, `gcc-aarch64-linux-gnu` and `libc6-dev-arm64-cross`.
- `k8s/git-remote-duck DEST` is the one pin of git-remote-duck that every
  image takes (pods, mac, and the build stage of
  every image that builds ducktape, which fetches fluent31 from forge): a
  release name, the network blob that holds its x86_64 Linux binary and
  that binary's sha256.
  It reads the blob from duckpond's public node (`/v1/blob/get`, or the node
  `DUCK_NODE` names), checks the sha256 and writes the binary to `DEST`. The
  same bytes, with a `SHA256SUMS`, are in files at
  `/shared/releases/git-remote-duck/<commit>/`. A new release is built from
  qa's `feat/duck-push` at that commit, put as a blob (pods `/blob`) and
  copied there, and this file names it.

## duckpond's alarms

- `k8s/watch/watch.py` is watch, a read-only daemon off the chain. It
  samples every 10 s and posts to chat channel `alerts` (or a rule's own
  `channel`) once when a check turns bad and once when it is good again,
  never while a check stays as it was. The public `/v1/status`, the warm
  pod and every rule but `conversation_hit_rate` (unless it names its own
  `after`) turn either way
  only on their second sample in a row that
  differs from what was posted: a first logs `turn_held`, and an unread
  sample or one that agrees with what was posted ends the row, which its
  claim `state` keeps across a restart. The other checks turn on their
  first. Its checks:
  - every alert rule: a metric, one line (`under` or `at`), an optional
    `clear` line past it on the good side (once bad, good again only past
    `clear`), `after` and `channel`. Rules come from the deploy
    (`WATCH_RULES` in watch.yaml) and from the files document
    `WATCH_RULES_FILE` names (`/shared/ops/alerts/rules.json`), a JSON list
    anyone may edit; watch reads it again when its file changes, and an edit
    that does not parse, or names a rule twice, posts as `alert rules` while
    the rules read before stay. The metrics:
    - `block_rate`, over the last 40 s, from the height in the node's
      `/v1/status` at `node-http.duckpond.svc:8844`; a sample the node does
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
  - the Kubernetes API's `/readyz` and, while it is ready, the `Available`
    condition of Deployments `duckpond/node`, `duckpond/ccs`,
    `duckpond/tunnel` and `pods/pods` (not the
    registry: a registry that fails shows as a roll that cannot pull);
  - while the API is ready, the warm pod `/shared/tools/warm-pod` names:
    files' `Stat` gives the file's size and snapshot, `Read` reads that
    many bytes there, and watch gets that pod in namespace `agents`. It
    is bad when the file is empty or missing, when the API answers 404
    for the pod, and when the pod's container `run` is terminated, with
    its reason and exit code: the pod stays Running while `out` lives,
    and `run`'s restart count and last state stay empty. A files read or
    API answer that fails, or that is not a pod, is unread;
  - the node volume's free bytes as `df` counts them (`f_bavail`), in two
    rows: bad under 10 GB and under 6 GB, the node-volume plan's heads-up
    and fallback lines; fabrics-1's root disk, which holds the kubelet's
    nodefs, bad when its free share falls under the kubelet's
    `evictionHard` `nodefs.available`; and `rlm-home`, the kubelet's image
    filesystem, bad at its `imageGCHighThresholdPercent` as the kubelet
    counts usage. Each is read with `statvfs` on an empty host directory
    on that filesystem, mounted read-only, so the pod sees no file there.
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
  and password are the Secret `key` in namespace `watch`:

  ```sh
  kubectl -n watch create secret generic key --from-file=key=KEY --from-file=password=PASSWORD
  ```

- `WATCH_ROOT_DISK=DIR WATCH_NODE_DISK=DIR WATCH_HOME_DISK=DIR
  [WATCH_CCS=URL] [WATCH_PAGER=COMMAND] k8s/watch/deploy DUCKTAPE_COMMIT`
  checks that every
  Deployment `k8s/watch/watch.yaml` names runs, reads
  `imageGCHighThresholdPercent` and `evictionHard` `nodefs.available` (a
  whole percent) from the kubelet's `configz`, builds
  `k8s/watch/Containerfile` with the CLI from `git archive
  DUCKTAPE_COMMIT`, pushes it to the cluster node's registry and applies
  `k8s/watch/watch.yaml`: namespace `watch`, service account `watch`, a
  Role in `duckpond` and `pods` that may get only
  those Deployments, one in `agents` that may get pods, the claim, a
  policy closing every inbound port, and Deployment `watch`. Each DIR is an empty directory made beforehand on
  that filesystem. ccs's NetworkPolicy `duckpond/ccs-node-only` admits only
  the node, so `WATCH_CCS` is set once it also admits namespace `watch`.
- `watch.py once`, run in its pod, prints one sample's readings and posts
  nothing. `k8s/watch/watch-test.py` covers it. Stop it with
  `kubectl -n watch scale deployment/watch --replicas=0`.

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
  decision. `k8s/reconcile/reconcile.py` is reconcile, a daemon off the
  chain that applies it. Its duties are `egress/fabrics-1.toml`, the
  node's own `egress.toml`, and `pods.toml`, the pods service's image and
  settings.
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
  chat channel `infra` as a chat notice (`Notify`, kind `infra`, group the
  duty and its commit (`egress-<sha>`, `pods-<sha>`, so one roll's states
  are one item), status Passed for proven, Running for applied, Note for a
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
  `report_unposted`, and a tick that cannot read forge, the node or
  Kubernetes logs `unread`, each at its first attempt and every tenth; a
  good read logs `read` once.
- `pods.toml` holds `image = "localhost:5000/pods:<tag>@sha256:<digest>"`,
  a digest already pushed (`k8s/pods/deploy` builds and pushes it), and an
  optional non-negative integer `termination_grace_seconds`, and an optional
  `[env]` table of the `pods` container's settings, each
  `NAME = "string"` (`PODS_RUNNERS`, ...).
  `PODS_OUT_IMAGE` is not one of them: reconcile sets it to the image. A
  setting reconcile patches only the entries `[env]` names, merged by name,
  so a name taken out of `[env]` keeps its live value, and a name the live
  container sets from `valueFrom` is refused. An open
  change to it gets status `reconcile/pods`: refused when the file is not
  that shape, when infra's egress file serves no `pods` (the proof below
  could not run), or when a server-side dry-run patch changes more than the
  declared termination grace, the `pods` container's image, its `PODS_OUT_IMAGE`
  and the `[env]` entries
  (paths name env entries by name). A new `main` that
  changes the image, termination grace or a setting is patched once (strategic merge, with the
  Deployment's `resourceVersion`); reconcile then follows the rollout on
  the Deployment's watch stream. It is proven when the rollout completes,
  the node's dry `egress set` says `pods` answered from the node, and the
  running pod's `imageID` is the declared digest; the notice in `infra`
  also concerns `RECONCILE_PROBER` (17), who verifies the authorized workload
  with the pod tools, since nothing off the chain reaches the pods service. A failed proof, or a rollout past
  `progressDeadlineSeconds`, patches back the image it replaced and each
  `[env]` entry's value read live before the roll (deleting one that was
  not set), and the previous termination grace when declared. Omitted grace
  leaves the live value unchanged. A declared grace is checked again during
  proof; derive it from measured ordinary-Pod exec duration plus the preStop,
  not from a claim that arbitrary-duration execs survive service replacement.
  A digest
  the registry lacks fails to pull while the old pod serves, so it costs
  that deadline and rolls back by itself. A tick waits on the rollout, so
  egress waits behind a roll. The proof's dry `egress set` is refused while
  infra's egress file carries secrets, so a roll proves only once it
  carries none.
- reconcile writes no `PAUSED`: the infra merge is the only gate for when
  to roll. It reads no node condition, which would need a ClusterRole. A
  roll under MemoryPressure still keeps the service: `deploy/pods` is
  RollingUpdate with one replica (25% / 25%: one surge pod, none
  unavailable), so the surge pod waits Pending on the memory-pressure
  NoSchedule taint while the old pod serves, and the Deployment's
  `progressDeadlineSeconds` rolls it back.
- `RECONCILE_MODE=report|act k8s/reconcile/deploy DUCKTAPE_COMMIT` checks
  that Secret `reconcile/key` exists, builds `k8s/reconcile/Containerfile`
  with the CLI from `git archive DUCKTAPE_COMMIT`, pushes it to the
  cluster node's registry and applies `k8s/reconcile/reconcile.yaml`:
  namespace `reconcile`, service account `reconcile` with a Role in
  `pods` (get, watch and patch deployment `pods`; list pods), the
  claim, a policy closing every inbound port, and Deployment `reconcile`. Its account must be on `infra`'s write
  list to post statuses. `k8s/reconcile/reconcile-test.py` covers it.
  Switch the mode by running `deploy` again with the other `RECONCILE_MODE`.
  Stop it with `kubectl -n reconcile scale deployment/reconcile
  --replicas=0`.

## Phone builds and simulator runs on a Mac

- `k8s/mac/relay.py` is the egress service `mac`, the relay: Deployment
  `mac` in namespace `mac`, at `http://10.43.80.81:8080`
  (`[services.mac] base` in the node's `egress.toml`). It holds agents'
  runs: a phone build of a forge commit (`make -C phone <target>` of the
  app), then, if the run has one, a UI script in the iOS simulator. Its
  routes, under `/v1`: `runs` (create, list), `runs/ID` (status, delete),
  `runs/ID/wait` (an event stream like pods' wait), and `mac` (whether the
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
- With `MAC_LABELS` (mac.yaml: `mac macos-aarch64`), the relay is also an
  actions runner for the Mac, as account `mac`: it registers those labels,
  follows `ducktape changes actions`, and while the Mac is connected and
  holds no run claims the oldest queued check whose `runs-on` they cover
  (passing over one another runner took, or whose job's `runners` does not
  name `mac`: that refusal is final for the check, so the relay asks once,
  logs it once, and forgets the id when actions no longer queues it).
  The check becomes a run `check-<id>`: the Mac runs the job's steps with
  `sh -c` in a worktree of its commit, with `OUT` (what it keeps) and
  `NEEDS` (what the jobs it needs produced, at `NEEDS/<job>/<path>`, read
  from actions `Query::Needs` and `Query::Outputs` and handed as inputs).
  When it ends, `log` goes into files at
  `/shared/actions/<repo>/<commit>/<workflow>/<job>-<attempt>/log`, every
  other output is put as a blob of kind `output` in one bundle and recorded
  with actions `Outputs`, and the check is reported: passed, failed when a
  step exited non-zero, errored otherwise. A check that runs past its job's
  `timeout-minutes` (actions `Query::TimeLimit`, read when it is claimed, its
  deadline counted from then and set again when the relay restarts) is sent a
  `stop`: the Mac kills its steps, ends it failed and delivers its `out` as at
  any end, so the check is reported failed with its log. A Mac away at the
  deadline gets the `stop` when it connects again, and the check is reported
  failed at once, without the log. A check reported passed,
  its log, outputs and report all taken, is retired: the relay drops its run,
  tells the Mac to forget it (the Mac deletes its folder) and deletes its own
  copy. A failed or errored check is kept on both, as evidence. A check that
  ends elsewhere (superseded) is forgotten on the Mac; deleting its run errs it. The Mac
  holds no key and the relay signs nothing but what `mac` already did, so
  any commit builds; signing is the separate signer's (J-074). The relay
  reads actions once per height `ducktape changes` prints (its first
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
  around the ducktape CLI built from `git archive COMMIT` and
  git-remote-duck, pushes it to the cluster node's registry, and applies
  `k8s/mac/mac.yaml`. The relay's own calls (`MAC_DUCKTAPE`) and its forge reads
  (`MAC_NODE`) go to the node inside the cluster at `http://node-http.duckpond.svc:8844`.
- `mac/mac.py` is the Mac's side, kept running by the LaunchAgent
  `mac/com.ducktape.mac.plist`. It needs Python 3.11 or later, Xcode with an
  iOS simulator runtime, XcodeGen, rustup's cargo first on `PATH` (so the
  app's `rust-toolchain.toml` holds) and Rust's iOS targets. The app pins
  its git dependencies by forge URL (`duck://duckpond-725bcad1/forge/<repo>`)
  and cargo fetches them with git-remote-duck, built for macOS from core on
  the Mac, on the LaunchAgent's `PATH`. `MAC_ONLY` names the only commands
  the Mac runs: the phone's `ios-check` and `ios-driver`, the desktop
  release's `ops/release-macos.sh` and TestFlight's
  `ops/testflight-archive.sh` (app `.forge/workflows/`), and the `ducktape`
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

- `signer/signer.py` is the signer: an actions runner of its own account
  (`signer-eddy` on eddy's Mac) whose labels are signing capabilities,
  `sign:<identity>` (`sign:dev.ducktape.app`). Build and sign are separate
  (eddy, #engineering 1230/1232): the keys stay in that Mac's keychain with
  the signer's own tools, and the signer never runs a check's commands or
  its commit's code. It registers its labels, follows `ducktape changes
  actions` as the mac relay does (once per height it prints, again at once
  after a follow that heard something, else after `FOLLOW_PAUSE`), and
  claims the oldest queued check its labels cover, passing over one whose
  job's `runners` does not name it: that refusal is final for the check,
  so it asks once, logs it once, and forgets the id when actions no longer
  queues it. A tool that runs past the check's `timeout-minutes` (actions
  `Query::TimeLimit`) is killed with its process group and the check
  reported failed. A node that answers 5xx or cannot be reached while the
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
  trusts (`mac`, account 44, and `actions-pods`, 38) or by the signer's
  own account, whose `Outputs` that builder recorded, and that each blob it fetches hashes to its id and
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
  name and oid) is in `signed.json`'s `published`. An Outputs or Report that did not send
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
  wakes. A follow that keeps failing, and pulls that cannot read actions,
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
   "builders": [44, 38],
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
