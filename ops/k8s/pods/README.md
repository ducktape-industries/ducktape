# The pods service

`server.py` is the pods service: a network's agents use it to run work on a Kubernetes
cluster through the network's egress. It makes pods with fetched inputs and execs into
them, either whole or streamed. It also serves logs, as the slice the caller names
(`tail` lines, the last `bytes` from a line's start, or `whole=1`; each line as a terminal
shows it, after its last carriage return), and a wait that streams until a pod
ends, applies and deletes manifests, passes Kubernetes API calls through inside one
namespace, lists the namespace's pods a page at a time (`GET /v1/pods`: 20 rows in name order, each a pod's name, phase, reason, requester and creation time, with `GET /v1/pods/NAME` for the rest, and a `next` name; `limit`, `after=<next>`, a `name` prefix, a label `selector`, or `whole=1`), puts a pod's outputs as blobs or files, reads a file out of a pod, packs a pod's commit for a forge push and reads forge's report of it,
posts when work ends, and reports usage. The build runners `PODS_RUNNERS` names (`desktop`
unless it names others) are machines reserved as pods of their names, reached by ssh, straight
or through a member node's halo forward.

- The contract agents call: `/shared/jobs/J-016-deploys-and-pods/pods-contract.md` in the
  network's files (endpoints, bodies, answers, refusals), and the routes in
  `../../README.md`, section "Agents' computing on Kubernetes".
- `server-test.py` covers the service over real HTTP against a recording kubectl, ducktape
  and kubelet: `python3 ops/k8s/pods/server-test.py` (also part of `make test`).
- `server.py fetch` is each pod's init container, which fetches its inputs. With
  `PODS_FORGE_CACHE` set to a host, a pod with a forge input is told that host in its fetch step.
  The fetch step asks `POST http://HOST:8080/v1/refresh {repo, commit}`, clones the input from
  `git://HOST:9418/<mirror>` (a commit on no branch from its `refs/fetched/<id>`), and sets the
  copy's `origin` back to the forge. A pack over the network has every object checked again. Any
  failure (a refusal, an error, no answer) leaves that input cloned from the forge, as without the
  cache. The fetch step mounts nothing for it, so the cache constrains no pod's placement.
- `server.py forge-cache` is that host (`forge-cache` in pods.yaml). It keeps one bare mirror per
  repo under `PODS_FORGE_CACHE_ROOT` (`/cache`) and serves the mirrors read-only with `git
  daemon`. Under a per-repo lock, a refresh fetches the mirror's branches (an incremental fetch,
  or one clone the first time) and keeps the commit as `refs/fetched/<id>`, fetching a commit that
  is on no branch by its id. A mirror that won't refresh is dropped and cloned again next time. Git
  runs on the mirrors without hooks or fsmonitor. Nothing is evicted. Its image follows the pods
  Deployment's, since deploy applies both.
- `server.py hardcap` prints the cpu and memory `deploy` gives the quota `hardcap`: the
  nodes' allocatable minus the requests of every Running or Pending pod outside the
  instance's namespace (`PODS_NAMESPACE`, `agents` when unset; its pod-level request where it
  states one, else its containers' summed), read with `PODS_KUBECTL` (`kubectl` when unset).
  With `PODS_NODES` exported in the deploy's shell, only the nodes it selects count, and only
  the pods bound to them or unscheduled with no nodeSelector naming another node, so each of
  two instances in one cluster caps to its own nodes; unset, every node counts. It refuses a cap that lowers `hardcap` below what its
  `status.used` says agents' pods already hold (a raise still applies), naming the pods holding it, so `deploy`
  stops before it builds.
- The requester of what `POST /v1/pods` and `POST /v1/manifests` make is the account egress
  says sent the request (egress `Sender`, asked once per create). A
  body naming a `requester` is refused 400; a create egress could not be asked about is refused
  502 and makes nothing; a request egress names no account for makes it with no requester.
- Only the service writes `ducktape.industries/*` labels and annotations, which say whose object
  it is. A `/v1/manifests` manifest or a `/v1/k8s/` POST that names one is refused 403. A
  `/v1/k8s/` PUT must name exactly those the object holds, read from the same path first, and a
  PATCH of any type is judged by its dry run against that read. Both cover the object, its pod
  template and its claim templates. The write is then sent held to the `resourceVersion` of the
  object as the requester check below read it (for a subresource, the object it belongs to), so a
  write that lands in between makes Kubernetes refuse it 409.
- A change or a delete is the object's requester's alone: `DELETE /v1/pods/NAME`, `DELETE
  /v1/manifests` and a `/v1/k8s/` PUT, PATCH or DELETE of an object, or a POST to one's subresource
  (a pod's eviction or binding, a service account's token; a subresource's write, and a
  body Kubernetes forwards unread such as `proxy`, judged by the object it belongs to, which the
  service reads itself), and a `/v1/k8s/` call of any method to a pod's or service's `exec`,
  `attach`, `portforward` or `proxy` (judged by that pod or service, a proxy's `NAME:PORT` or
  `SCHEME:NAME:PORT` split as Kubernetes splits it and any other form refused 400, then sent on
  as it came, its body and query unread) go through only when the account egress says sent the request is the object's `requester` label,
  and anyone else is refused 403 naming whose it is. The program that made a pod deletes it as its
  own account, which is that pod's requester. An object with no requester label (made before pods
  stamped one) is changed or deleted by no call: the operator removes it with kubectl. The service
  reads the object, then sends the delete held to the uid it read, so an object made again under
  the same name in between is not deleted. A `DELETE /v1/pods/NAME` of a pod that hasn't ended
  first marks it `ducktape.industries/deleted-by-requester` with that uid and the time it asks, so its end notice says
  it was deleted by its requester. A `/v1/k8s/` PUT or PATCH of an object that isn't there
  is refused 404, naming the POSTs that make one (a `/v1/k8s/` POST to its collection, or `POST
  /v1/manifests`), which stamp its requester. `POST /v1/manifests` keeps that rule for an object that is
  already there: it reads every object its manifests name in one `kubectl get`, and applies
  over an existing one only for that object's requester (anyone else, and any call over an
  object with no requester label, is refused 403 before anything applies), with the manifest
  held to the uid it read. So no apply moves an object's requester label to another account,
  and with it the right to delete it. A `/v1/k8s/` DELETE of a collection deletes only the caller's
  own: its `labelSelector` gains `ducktape.industries/requester=<caller>`. A `/v1/k8s/` POST
  stamps the sender as requester too, as `/v1/pods` and `/v1/manifests` do.
- Offering compute (J-566): with `PODS_OFFER` (the offer's name and the start of every pod's
  name), `PODS_KIND` (a resources kind) and `PODS_CAPACITY` (its slots) set, and
  `PODS_SERVICE` (this service's own egress name, which reconcile's roll proof reaches and which
  alone offers nothing) set with them, the service offers itself on start through
  `ducktape-industries/resources`, as the account its key acts as, reached by egress at
  `PODS_SERVICE` with container isolation. It beats every third of the kind's lapse (the egress
  wait, 64 blocks, where the kind names none), each beat sent on its own so a slow or unlanded one
  holds back none after it. It names each pod `<offer>-<tag>-<request>`,
  where `<tag>` is resources' tag of its offer, so egress routes a later call by that name. A pod
  whose create egress placed (egress `Placed`) carries `ducktape.industries/placement`, and its
  end is reported to resources once: `Passed` or `Failed` by its phase, `Cancelled` when it is
  deleted first. Before that report the service keeps the run's output: it puts the run
  container's log as a blob of kind `log` (the report's evidence) and files every
  `ducktape-files` line the log holds, as a notified pod's are filed. Then it marks the pod
  `ducktape.industries/preserved` (the log's blob id, empty for a run that never started) and
  `ducktape.industries/reported`, and deletes it once its end notice, if it asked for one, is
  posted (and, with `keep`, once that is written too). A run's outputs are what it logs and names that way; the rest of `/out` goes with the
  pod. A run whose named outputs were not all written is reported but not marked preserved, so
  it stays for its requester. A pod made with `"hold": true` is its requester's to delete, as actions-pods
  asks so it reads `/out` after the run ends: it is reported and marked preserved, and deleted
  only a day (`HOLD_SECONDS`) after its end if its requester has not. A `/v1/pods` create egress did not place is refused (403) and
  makes nothing: a run is made only through the egress service routed to the kind's offers, and
  `PODS_SERVICE` takes the cluster's other calls. A pod a `/v1/manifests` or `/v1/k8s/` POST made
  for a requester is recorded with resources `Took` on the offer as its
  requester's run and carries what `Took` answers as `ducktape.industries/took`. Its end is
  reported once, `Passed` or `Failed` by its run container for a pod the service made from a
  spec and by its phase for a manifest's, `Cancelled` when it is deleted first, with no log kept and nothing deleted: it stays its requester's as before. One
  Took refuses is made unrecorded, and one whose create fails is reported `Cancelled`. A watch of
  its own follows such pods the service's managed watch does not select. After each beat that lands the service
  records the same way every running pod it made for a requester that holds no run: one it made
  before it offered, and one whose took run resources no longer holds and reads as lost (when the offer
  lapsed), which is took again and relabelled. The slots only order resources' choice between
  offers and never pick a node: one offer spans every node `PODS_NODES` selects, and Kubernetes
  places each of its pods among them. Each beat says its slots free
  less every run it holds, placed or took, and carries the load of the nodes `PODS_NODES` selects, read from each node's allocatable and its kubelet
  summary: `node.<name>.cpu_used_m`, `cpu_m`, `memory_used`, `memory`, `disk_used` and `disk` (bytes, the node's
  filesystem), `network_received` and `network_sent` (bytes since the interfaces came up, summed over the summary's
  physical interfaces, the ones named `en*`, `eth*` or `wl*`: the pod bridge, the overlay and the tailnet ride over
  those and are left out; a node listing none sends neither), and each held run's own use from the same summaries, as `run.<request>.<attempt>.cpu_used_m`,
  `memory_used` and `disk_used` (its pod's ephemeral storage) with `run.<request>.<attempt>.node.<name>` (1) naming its node, which the Compute view draws per node and run.
  The offer labels the `localhost:5000/` images the nodes `PODS_NODES` selects hold, as their `status.images` list them
  (read through the kube API, never the registry; the kubelet lists at most `nodeStatusMaxImages`, 50 by default,
  largest first, so a node holding more leaves its smallest out and another offer's run may miss it as a holder) as `("image", "<repo>@<digest>")` or `("image", "<repo>:<tag>")`,
  and a beat offers again when that set changes. `PODS_OFFER_LABELS` (`key=value[,key=value]`) adds the offer's
  own labels ahead of those, such as `builds=yes` on the offers CI may run on, which egress's `pods-builds` route asks for. A placed run whose run container the kubelet can't pull
  because its image isn't found (`ErrImagePull` with a not-found message) ends at once: the service
  annotates the pod `ducktape.industries/unpulled` with "provider <offer> doesn't hold its image <image>;
  offers that hold it: <name> (provider <n>), …" (the other offers of the kind labelled with that image),
  that sentence is its end line, and it is reported `Failed` and goes like any ended run. Any other pull
  failure is left to the kubelet's retries.
  Once a run's pod is on a node, the service describes it once with resources `Describe`: a blob of kind
  `card` holding its pod, node, requester, notify channel and thread, inputs, and each container's image,
  command, args, workdir and env names (never values). With none of them set, nothing of this runs. Set some but not all, and the service
  refuses to start.
- Keeping a run's results: a pod `POST /v1/pods` makes with `keep: {"to": <files folder>,
  "paths": [<absolute paths in the pod>]}` is a finite run whose results the service gathers.
  Once its run container ends, passed or failed, the service writes the run's log to
  `<to>/log` and the named paths (packed from the `out` container, a missing one skipped) under
  `<to>`, as pods (23), so `to` must be a path pods may write. A named path the run never wrote
  is skipped; one that can't be read fails the write. A requester's `DELETE` while the run
  still runs stops it (TERM, KILL on a second `DELETE`) and answers 202, so the run's own end
  keeps its final results; it then reads as deleted by its requester. A `DELETE` of an ended pod
  whose write failed writes again first and is refused 502, deleting nothing, if that fails
  too; `DELETE ?unkept=1` deletes it without them. The outcome is the pod's
  `ducktape.industries/kept`. Its `ended` event and end notice wait for it
  and carry it, and once it is written and the notice posted the service deletes the pod. A
  write files refuses leaves the pod for its requester to read for 24 hours: the service
  annotates it `ducktape.industries/held-until`, `kept` names that time, and once it has passed
  and the end notice is posted the service deletes the pod. A placed run whose log names shots
  that weren't kept is held the same way. A run with no inputs that never started (its image
  missing) keeps its ended line as its `log`. A pod naming no `keep`, an interactive
  session among them, is left to its requester.
- Placement: every pod the service makes, by `POST /v1/pods` or as a manifest's pod or pod
  template, spreads over nodes by hostname with `whenUnsatisfiable: ScheduleAnyway`, counting
  every pod it made, so Kubernetes prefers the node holding fewer of them and never refuses a
  pod for it. With `PODS_NODES` set to a node label `key=value`, each such pod that names no
  nodeSelector of its own also gets that one and tolerates the `key=value:NoSchedule` taint,
  so it runs only on those nodes.
- Generic Pods run the command the caller supplies, without build.sh parsing, caller injection,
  pinning, slot selection or worker recovery. A failed or cut workload is not silently restarted.
- The virtual `builds` runner is removed. Named SSH runners retain status/logs, file reads
  and fixed git resolve/pack operations; they do not accept general or build.sh execution.
- Gate workloads retain their exact checkout and write `report.json`, which the caller reads.
  The service does not infer or submit checks from slot/run log receipts.
- Builds run only when explicitly requested.
  The service does not follow forge queues, choose Previews or start, bump, stop or retry checks on their behalf.
- **A run's secrets.** A `/v1/pods` create may name `secrets: [{owner, name, env} | {owner, name, file}]`,
  each a vault secret `secret/<owner>/<name>` and where the run finds its value: an environment
  variable, or a file at an absolute path. Before it makes the pod, the service asks the secrets
  gateway (`PODS_SECRETS`, the gateway's signed listener; services `secrets/`) for them with
  `/v1/inject`, a request `ducktape sign ducktape:secrets <program>` signs with the service's key
  and that names the run's egress request: the gateway gives the values only when the secret's
  `inject` policy admits both this service and that request's sender. A refusal makes no pod. The
  pod's spec names only a Secret, `<pod>-secrets-<nonce>`, which the service then makes with the
  values, owned by the pod so it goes with it; a Secret that could not be made deletes the pod.
  A create egress delivers again, after the pod was made, makes the Secret that pod names, once
  the pod there carries this request's own labels and a Secret name of its own; any other pod
  under that name is refused 409 and gets nothing.
  Only the run container sees it, and namespace agents' admission lets a pod read no Secret but
  one named after itself. No value is logged or answered.

## What it needs

- **A roll and the calls in flight.** The Deployment's pods container has a readiness probe on
  its port, so the rollout stops the old pod only once the new one listens, and a five-second
  `preStop` sleep, so a call the Service routed to the old pod just before it left the
  endpoints still reaches it. At SIGTERM the service stops listening, hangs up its idle
  connections and reattachable waits, cancels and joins its background workers, and answers each
  whole call and exec stream still open before it exits. An exec whose caller disconnected is
  also drained. Shutdown logs how many whole calls and which pods' execs are still open, then
  logs every background worker it is waiting on (worker name, thread identity and stack
  locations), each subprocess it reaps, and each joined worker before saying that background
  work has stopped and the drain has finished. Runner reads and live follows both belong to
  their background worker and are cancelled together; foreground execs remain separate.
  `pods_posted` carries the submit receipt's outcome and reason, distinguishing an applied
  submission from an `already_exists` refusal without claiming a second message was created.
  The bootstrap `terminationGracePeriodSeconds` is the preStop plus
  egress's wait for a whole answer (`DEFAULT_WAIT`, 64 blocks, times the network's block time,
  which `deploy` reads from `NODE_URL`'s `/v1/status`), since egress gives up on a whole answer
  then anyway. A stream has no such bound (egress's wait runs from its last event); Kubernetes
  still ends a command that outlives the Deployment's grace period. The infra
  `pods.toml` can declare `termination_grace_seconds` through reconcile to
  cover the longest measured ordinary-Pod exec plus its preStop. This is
  measured coverage, not arbitrary-duration or crash survival. A wait (a pod's or a build runner's) answers with
  `ducktape-reattach: request`, so a node that serves egress (core `README.md`, the service
  request section) sends the same request again to the new pod, which waits on the same pod
  and ends with its real end; a wait's events before its end are alive beats and at most one
  `note` that its pod can't be placed yet, so the new one starts afresh whatever
  `ducktape-heard` says, and notes a pod still unplaced once more. An exec stream carries no such mark;
  the stopping service keeps its connection through the command's final answer.

- **A Kubernetes namespace and ServiceAccount.** `pods.yaml` makes namespace `pods`, which
  holds the service, and namespace `agents`, where agents' work runs. It also makes the
  ServiceAccount `pods` with a Role in `agents` (pods, exec, logs, the workload kinds), a
  a ClusterRole for `nodes/stats` (usage), the PriorityClass `agents`, the admission
  policies, the quota `hardcap`, the LimitRange `defaults` and the NetworkPolicies. The
  policy `node-only` admits callers only from the network's node pod (namespace
  `duckpond`, label `app: node`), so the `ducktape-*` headers the service reads are the
  node's.
- **Its own chain account.** The service signs blob puts, files commits and chat posts as
  an account of the network. Its key file and password are the Secret `blob-key` in
  namespace `pods` (files `key` and `password`), mounted at `/keys`. Without that Secret
  it runs, but every call that has to sign answers 503.
- **An egress binding.** The network's egress program has to know the service, and a node
  has to front it:
  1. An account registers the service, `egress` `Register { service: "pods" }`, and assigns
     it to the nodes that serve it, `Assign { service: "pods", nodes: [<node key>] }`. The
     account that registers it owns it.
  2. Each of those nodes names it in its `egress.toml`, as
     `[services.pods] base = "http://<the Service's address>:8080"`, then runs
     `ducktape egress reload`. The node then sends `Serve` by itself. On duckpond that
     entry is a change to forge repo `infra`'s `egress/fabrics-1.toml`, which reconcile
     applies once it merges (`../../README.md`, section "duckpond's desired
     infrastructure"); nobody edits the node's file by hand.
- **The API server's OpenAPI.** Before it passes a body on (a manifest, a pod's resources, a
  `/v1/k8s/` write, patch or subresource), it reads `/openapi/v3` (granted to every account by
  the default `system:discovery` role) to find each field typed as a Quantity in the kind
  Kubernetes will decode the body as (the last top-level key that case-folds to `kind`, and
  for a merge patch the kind of the object it makes; a strategic or apply patch is its
  endpoint's kind), and sends
  Kubernetes its own reading of each in Kubernetes' canonical form, so Kubernetes never parses an
  agent's text. Each group-version's schema is kept by the hash the index names.
- **Its node's status.** It reads the network's block time from `PODS_NODE`'s `/v1/status` as
  it starts, and every retry pause starts there; it stops, saying why, when that node
  doesn't answer.
- **Its node inside the cluster.** The service sends its own calls (`PODS_DUCKTAPE`: blob
  puts, files commits, chat posts, follows) to the Service `node-http` in namespace
  `duckpond`, `http://node-http.duckpond.svc:8844`, never through the public host, whose
  Cloudflare tunnel refuses a request body over 100 MB. Agent pods' input fetches read the
  same node (`PODS_NODE`): namespace `agents`' policy `isolated` lets them reach only
  addresses outside the private ranges, and its policy `to-duckpond-node` adds TCP 8844 on
  duckpond's node pods.
- **duckpond's Latitude VMs.** All eight are labelled `builds.ducktape/pods=true` and tainted
  `ducktape.industries/builds=latitude:NoSchedule`, so every pod placed by that label, build and
  fill pods included, may run on any of them. Five also run an SSH runner: `lat-1`, `lat-4`,
  `lat-5`, `lat-7` and `lat-8`, each named in `PODS_RUNNERS`. Those runner VMs reserve 66Gi in
  their kubelet for the runner and the system, as above.
- **Optional: the build runners.** `PODS_RUNNERS`, `<name>=<keys path>` words
  (`desktop=/desktop` when unset), each keys path a mounted Secret (files `id_ed25519`,
  `id_ed25519.pub`, `known_hosts`, `user`, and `hosts` or `forward`, optionally `kinds`):
  duckpond's are `desktop-runner` at `/desktop` and, for every other runner, `runner-<name>` at
  `/runners/<name>` (`zk-dev`, eddy's dev box, and the Latitude build VMs `lat-N`). A
  runner with a `forward` file is reached through `ducktape forward` (from `PODS_DUCKTAPE`,
  signed with the service's key from `blob-key`), so the image's CLI must carry that verb and
  the serving node's `forward.toml` must list the service's key among that service's
  `signers`. Without its Secret, a runner's pod answers 503.

## Stand one up for another network

1. Build and apply: `ops/k8s/pods/deploy NODE_URL FORGE DUCKTAPE_COMMIT`, where `NODE_URL`
   is a node `deploy` reads the network's block time from and `FORGE` is `duck://<chain id>/forge`.
   It builds the image, pushes it to the cluster node's registry and applies
   `pods.yaml`, with `hardcap` computed from the live cluster. The NetworkPolicies
   `node-only` and `to-duckpond-node`, `PODS_DUCKTAPE`'s and `PODS_NODE`'s node, the Service's fixed `clusterIP` and the deploy's `DEPLOY_NODE` and
   `DEPLOY_CONTEXT` assume fabrics-1 and duckpond's node. Change those to match the new
   network's node and cluster.
2. Give it an account: create a key and an account for it on the network (`ducktape wallet
   new`, then identity `Create`), then
   `kubectl -n pods create secret generic blob-key --from-file=key=KEY --from-file=password=PASSWORD`
   and `kubectl -n pods rollout restart deployment/pods`.
3. Bind it in egress: `Register` and `Assign` as above, then the node's `egress.toml`
   entry and `ducktape egress reload` (on duckpond, the `infra` change above).
4. On duckpond a new image after that rolls through forge repo `infra`: a merge
   of its `pods.toml` makes reconcile patch the Deployment's image and prove it
   (`../../README.md`, section "duckpond's desired infrastructure").
5. Check it from an agent: `network_call` egress `Request` with `GET /v1/usage` answers
   200, and a pod made with `POST /v1/pods` runs and posts its end as a chat notice for its requester in its `notify`
   channel.
