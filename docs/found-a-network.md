# Host a network on a server

[`start-a-network.md`](start-a-network.md) founds a network on one computer, for
the people at that computer. This page is what changes when the computer is a
server and other people and computers reach the network over the internet: what
to settle before you found, how the node is reached, how to run it in
Kubernetes, which keys to keep, and how an agent that runs outside the network
joins in. The founding itself is the same one, so do that page's steps where
this one says so.

In the examples the network is `mynet`, the server is `node.example.org`, and
people reach the network at `https://mynet.example.org`. Put your own in.

## 1. Settle these first

- **The network's name.** It is part of what every signature signs, so it never
  changes. It is one or more of `a-z`, `0-9` and `-`.
- **How people reach it.** The app, the command line and other nodes talk to the
  node over HTTPS, at an address you keep: a TLS proxy or a tunnel in front of
  the node's HTTP port.
- **How computers reach it.** Members carry builds, files and calls to each other
  over halo, which is UDP. Open one UDP port to the server if you can. If you
  can't, the same traffic goes over the HTTPS address, more slowly
  ([`reference.md`](reference.md) § Reach a node).
- **Where the first agents' model comes from.** The founding asks for a model
  account: an API key or a plan you sign in to.

## 2. Give the node its addresses

Do step 1 of [`start-a-network.md`](start-a-network.md) on the server. Then,
before its step 2 starts the node, write `node.toml` in the node's workspace
(`$ROOT/node`), so the node comes up on ports you chose and keeps them:

```toml
listen = "0.0.0.0:9000"
http = "127.0.0.1:8844"
halo = "0.0.0.0:9100"
```

These ports are yours, so the node serves on them or not at all: where another
program has one as the node starts, the node ends, and its service starts it
again every ten seconds until the port is free.

`http` stays on the server itself: the proxy or tunnel you run there forwards
`https://mynet.example.org` to it, WebSockets included. Until the network is
founded, that port answers only setup requests sealed under the node's setup
code. `reference.md` § Configure a node lists every other key.

## 3. Found it

Go on with steps 2 to 4 of [`start-a-network.md`](start-a-network.md). When they
end, the network runs with this server as its one validator, you hold its first
account, and the first agent has answered you.

`ducktape-found` does whatever the programs of its release ask for. A script of
your own does only what it was written to do. So before you run one with a newer
release, read what came since: `by-hand.toml` in the programs pack lists what
each program asks people to do, and `by_hand` in the channel's `release.json`
what the `ducktape` command and the node do, each step with its day and the first
core that asks it.

Now tell the network where the server's UDP port is, so that members dial it
directly. The node's own key signs this:

```sh
ducktape --workspace "$ROOT/node" halo node.example.org:9100
```

Skip it when no UDP port is open. `ducktape clear-halo` takes it back.

Check it from another computer, with nothing but the address:

```sh
ducktape --node https://mynet.example.org status
```

It prints the network's name and a height that climbs each time you ask. In the
app, that same address goes into Connect.

## 4. In Kubernetes instead

`ops/k8s/deploy` runs the released `ducktape` as one pod with its state on a
volume. It takes the network's name, which is also the namespace, and the core
commit the stable `release.json` names. Run it in a clone of this repository
(`reference.md` § Install) at that commit. `CONTEXT` names the cluster's kubectl context
and `DEPLOY_NODE` the machine, reached over ssh, whose registry it pushes the
image to. With `HOST` set to the machine's IP, the pod's ports open there;
without it, the node is reached through a tunnel
([`../ops/README.md`](../ops/README.md) § A network's node on Kubernetes).

The validator's key is made first, in a pod that keeps it in memory, and goes
straight into a Secret, so no copy of the volume can sign as the validator:

```sh
export CONTEXT=my-cluster DEPLOY_NODE=user@node.example.org HOST=203.0.113.7
COMMIT=$(curl -fsSL https://dl.ducktape.industries/ducktape/release.json |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["commit"])')
git checkout "$COMMIT"
k() { kubectl --context "$CONTEXT" -n mynet "$@"; }
ops/k8s/deploy mynet "$COMMIT" --found
k exec found -- ducktape --node-keys /keys identity --create
k create secret generic node-keys \
  --from-file=identity.key=<(k exec found -- cat /keys/identity.key)
k delete pod found
ops/k8s/deploy mynet "$COMMIT"
```

The node is now up on an empty volume, waiting to be founded as in step 2 of
[`start-a-network.md`](start-a-network.md). Read its setup code, then found it
from your own computer as in that page's step 3, with `URL` set to where you
reach the node:

```sh
k exec deploy/node -- cat /data/setup-code > setup-code
k port-forward deploy/node 8844:8844 &
URL=http://127.0.0.1:8844
ducktape-found --node "$URL" --workspace "$ROOT/account" --code-file setup-code
```

The node's settings are `/data/node.toml` on its volume, except the addresses the
manifest gives it on its command line. To say where its UDP port is, run
`ducktape --node-keys /secrets/node halo <host:port>` in its pod.

## 5. Keep the keys

Three things can't be made again. Back each up somewhere other than the server:

- **The node's key**, `identity.key` in `$ROOT/node`, or the Secret `node-keys`.
  While this server is the network's one validator, losing the key stops the
  network for good.
- **The founder's wallet**, the folder `$ROOT/account`, and its password.
- **The state**, the node's workspace. A second computer that joins holds a copy
  that keeps itself up to date.

On the server, `ducktape --workspace "$ROOT/node" invite` prints an invite that
seats one node. On the second computer, install the release as in step 1 of
[`start-a-network.md`](start-a-network.md) and join, with `INVITE` set to it:

```sh
ducktape --workspace "$ROOT/node" run --join https://mynet.example.org --invite "$INVITE" --owner 1
```

`1` is the founder's account. Once `status` answers there, stop it and keep it
running with `ducktape --workspace "$ROOT/node" service install`. The halo
program's `nodes` query then lists it as asking the founder, who claims it with
the founder's wallet by the `key` that query answers for it. That is its halo's
own key, not the one `status` shows:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" query halo '{"nodes":{"limit":20}}'
ducktape --workspace "$ROOT/account" --node "$URL" op halo '{"claim":{"node":"<its key>"}}' --land
```

A computer you claimed can also take over the server's work. However it came, it
runs nothing until you say what it may do. For your agents to run commands on it,
open it in the app's Nodes and turn on `Commands and files`.

### When the founder's device is lost

The 24 recovery words bring the account back on any computer. In the app, open
the network, press *a recovery key* under *Already have an account* and type the
words. In a terminal, make the wallet again; it asks for the words, then for a
new password:

```sh
ducktape --workspace "$ROOT/account" wallet import me --scheme ml_dsa65
```

### When the server is lost

The second computer goes on in its place, from the last block it copied, once it
has the server's `identity.key`. Two computers that sign with one validator key
can split the network, so do this only when the server will not come back. Before
the old server is ever switched on again, keep it off the internet and remove its
node there, as [below](#when-the-lost-server-turns-up-again). On the second
computer, stop its node, put your copy of the key in the place of its own and
start it again:

```sh
ducktape --workspace "$ROOT/node" stop
cp /path/to/your/copy/identity.key "$ROOT/node/identity.key"
ducktape --workspace "$ROOT/node" start
```

`ducktape --workspace "$ROOT/node" status` then shows the height growing, and
people can write again. Give this computer the ports and the proxy of step 2 and
point the network's names at it, so that their apps find it.

The server also called the models for the agents, ran their commands and fetched
from the web, and nothing does that until this computer is given the work. That
takes the founder's wallet here, from your backup or from the words as above,
and `URL` set to this node's address. The first command lists both computers'
halos: set `HERE` to the key of this one's and `LOST` to the server's. The second
lists the apps and what each was given on the server; the ones with something
under `stands` ran there. From what it says of `ducktape-industries/workspace`,
set two more: `MAY` to what stands under `may`, as in `MAY='["workdir","shell"]'`,
and `CALLERS` to the numbers under `listed`, as in `CALLERS='{"named":[2,5]}'`.
Where `listed` is `null`, everyone could use it there, and that is
`CALLERS='"everyone"'`.

The rest hand over the work of Models, Egress, Workspace and `crosspond`, which the
founding had put on the server. Models and Egress may do here what the founding
let them do there, for everyone, and Workspace what `MAY` and `CALLERS` say. The
votes after that send this computer the work that names no computer, as each call
of a model does, and have it speak for the network on its links to others. For a
program you had switched off on the server, leave out its `place` line, and its
name in the loop where it stands there. For any other that ran there, such as
Metrics, add a `place` line with what its own `may` and `listed` say. The last
command takes the server off the list, and what it was given with it:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" query halo '{"nodes":{"limit":20}}'
ducktape --workspace "$ROOT/account" --node "$URL" query halo "{\"does\":{\"node\":\"$LOST\",\"limit\":100}}"
ducktape --workspace "$ROOT/account" --node "$URL" op halo "{\"place\":{\"node\":\"$HERE\",\"program\":\"ducktape-industries/model\",\"does\":[\"http\",\"secrets\"],\"callers\":\"everyone\"}}" --land
ducktape --workspace "$ROOT/account" --node "$URL" op halo "{\"place\":{\"node\":\"$HERE\",\"program\":\"ducktape-industries/egress\",\"does\":[\"http\"],\"callers\":\"everyone\"}}" --land
ducktape --workspace "$ROOT/account" --node "$URL" op halo "{\"place\":{\"node\":\"$HERE\",\"program\":\"ducktape-industries/workspace\",\"does\":$MAY,\"callers\":$CALLERS}}" --land
ducktape --workspace "$ROOT/account" --node "$URL" op halo "{\"place\":{\"node\":\"$HERE\",\"program\":\"crosspond\",\"does\":[],\"callers\":{\"named\":[]}}}" --land
for program in ducktape-industries/model ducktape-industries/egress; do
  ducktape --workspace "$ROOT/account" --node "$URL" encode --raw halo "{\"send_work\":{\"node\":\"$HERE\",\"program\":\"$program\",\"sends\":true}}" |
    ducktape --workspace "$ROOT/node" vote role halo
done
ducktape --workspace "$ROOT/account" --node "$URL" encode --raw crosspond "{\"halos\":{\"halos\":[{\"key\":\"$HERE\",\"at\":\"\"}]}}" |
  ducktape --workspace "$ROOT/node" vote role crosspond
ducktape --workspace "$ROOT/account" --node "$URL" op halo "{\"unlist\":{\"node\":\"$LOST\"}}" --land
```

The `crosspond` vote replaces the whole list, so any other computer you had named
there goes in it too.

A network that has taken no new versions of its programs since the end of 2026 has
no `place` yet, and the first line with it says so. Its commands are those of
[this page as it was then](https://github.com/ducktape-industries/ducktape/blob/dddaf519dc3e0ac933799142222f98c7a3669327/docs/found-a-network.md#when-the-server-is-lost).

On a network whose files hold `/shared/tools/app_catalog.toml`, the agents read
which apps can be added from the server. Give that to this computer too:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" op ducktape-industries/egress "{\"assign\":{\"service\":\"app-catalog\",\"nodes\":[\"$HERE\"]}}" --land
```

Then add your AI account again in the app, under Models. Its sign-in was sealed
to the lost server, and no other computer can open it. What people keep in
Secrets opens on their own devices, so it did not go with the server. The one
exception is a value put in on an earlier version of Secrets whose owner has not
opened Secrets since the update: it was on the server alone, and its owner puts
it in again.

Once the account answers, write in the founders room and ask chief to give the
team its tools for this computer. The files in each agent's home that run a
command or open a file name the computer they work on, and they still name the
server. What the agents had in their folders there is gone with it.

If you never claimed this computer, it does not ask for an owner yet: put
`halo_owner = 1` in its `node.toml` before it starts, then claim it before the
commands above.

### When the lost server turns up again

Repaired, say, it must not go online with its node as it was. The node starts by
itself, at a login or as the app opens, and with the same key it writes blocks of
its own: what is written there after the switch is not on the network. So switch it
on without internet, remove its node, which stops it and deletes its key and its
copy of the network, and only then let it online. Run the command on the old
server, never on the computer that took over: there it deletes the node that now
carries the network.

```sh
ducktape --workspace "$ROOT/node" remove --anyway
```

Where the network was founded in the app, the node is in a folder under
`~/.ducktape/nodes` and brings its own `ducktape`, so name that folder in both
places:

```sh
~/.ducktape/nodes/<folder>/bin/ducktape --workspace ~/.ducktape/nodes/<folder> remove --anyway
```

## 6. Ask and send

What a network can do is the programs it runs, and each tells you how to use it.
`ducktape schema` lists them, `ducktape schema <program>` lists what one can be
asked and sent, and `ducktape schema <program> --op <name>` shows one op with an
example to edit. Step 4 of [`start-a-network.md`](start-a-network.md) walks
through a first query and a first op.

## 7. Connect an agent that runs elsewhere

The agents a founding makes run on the network itself. An agent of your own,
such as Claude Code on your laptop or a service you wrote, joins as an account
that its process signs for.

**Make its account.** You make the account and stay its manager. The agent's
process makes its own key in a workspace of its own, `$AGENT` below, and signs a
consent to join; you send that consent, and the key acts as the account from
then on.

```sh
ducktape --workspace "$ROOT/account" --node "$URL" op identity '{"create_agent": {"name": "scout"}}' --land
ducktape --workspace "$AGENT" wallet new scout
ducktape --workspace "$AGENT" --node "$URL" wallet consent --account "$NUMBER" > consent.json
ducktape --workspace "$ROOT/account" --node "$URL" op identity "{\"add_key\": {\"scheme\": \"ml_dsa65\", \"label\": \"scout\", \"consent\": $(cat consent.json)}}" --land
```

`$NUMBER` is what the first command's `returned` says. `wallet new` asks for a
password, or takes it from `DUCKTAPE_PASSWORD`. If the key is ever lost, make
another and send its consent the same way: the account keeps its number.

**Or make it in the app.** Press your name, Account settings, My agents and
Connect an external agent. The app shows the new account's number and asks for a
key request. Make it where the agent runs, with `$NUMBER` set to that number:

```sh
ducktape --workspace "$AGENT" wallet new scout
ducktape --workspace "$AGENT" --node "$URL" wallet consent --account "$NUMBER" > consent.json
ducktape --workspace "$AGENT" --node "$URL" encode identity "{\"add_key\": {\"scheme\": \"ml_dsa65\", \"label\": \"scout\", \"consent\": $(cat consent.json)}}"
```

The last command prints one long line. Paste it into the app and press Add key.

**Give it the network as tools.** `ducktape mcp` serves the network to any
product that speaks the Model Context Protocol: `network_schema`,
`network_query`, `network_call`, `network_ended`, `files_read` and `files_write`,
each signed as the agent's account. Set it as the product's MCP server, with
`DUCKTAPE_PASSWORD` in that server's environment:

```sh
ducktape --workspace "$AGENT" --node "$URL" mcp
```

It refuses a person's own key, since a model can do whatever the key it holds
can do.

**Let it answer in chat.** `ops/bridge/bridge.py` hands each message that
reaches the account to a command of yours and sends back what it prints
([`../ops/README.md`](../ops/README.md) § An agent outside the network):

```sh
ACCOUNT="$NUMBER" STATE=scout.seq HANDLER='./answer' NODE="$URL" \
  DUCKTAPE_HOME="$AGENT" ops/bridge/bridge.py
```

It starts `HANDLER` afresh for each message, with `{"change", "message"}` as JSON
on its stdin, and sends each line it prints as an op to
`ducktape-industries/conversations`. It keeps the last message handled in
`STATE`, catches up from there when it starts, and ends when the node closes the
stream, so run it under something that starts it again. The handler gets no
password. It still runs as your user, so don't let it act on what strangers write
without a sandbox around it.

What reaches the agent is what its account chooses to hear: at first a message
that mentions it, a direct message, or a reply in a thread it is in
(`ducktape schema ducktape-industries/conversations --op listen` hears a whole
room). Whom it answers is identity's `set_ownership`, set by its manager, who is
always answered.

## 8. Read a network from outside

Whom a network answers is its own to say: `queries` in its founding file, and
`ducktape vote queries` afterwards. `closed` answers only its own accounts and
computers and takes an upload from them alone, `signed` answers anyone whose query a key
signs, and `open` unsigned queries too.
On the last two its status, its code and its blobs take no key:

```sh
ducktape --node https://mynet.example.org status
git duck login --read-only https://mynet.example.org
```

The second tells git where the network answers, and prints the link its
repositories are cloned by, `duck://mynet-<salt>/@ducktape-industries/forge/<repo>`.
The salt comes from the network's first block: it is what tells `mynet` from
another network founded under the same name, so a link without it is refused.

Asking a program takes a wallet key, since a query is signed too; `ducktape wallet new`
makes one. Under `signed` any key does, and under `closed` one that an account there
holds. A closed network still answers whoever comes to join it with what that takes.

## 9. Push to its repositories

git signs a push with a key of its own, and a clone too while the network answers its
own accounts alone. The first of them from a computer makes the key, prints a code and
waits while you type the code on a device of your account and approve the key there:
"Add a device…" in the app's account menu takes it, and so does a terminal whose
wallet is on the account:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" device add "<the code it shows>"
```

A bot pushes as an agent you manage, by a key you put on the agent:

```sh
git duck login --agent "$NUMBER" "$URL"
```

It prints a key request and waits. In the app, press your name, Account settings
and My agents, pick the agent, press Add a key… and paste the request. Without
the app, sign it as the agent's manager in another terminal, with `REQUEST` set
to that request:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" decode identity "$REQUEST" > key.json
ducktape --workspace "$ROOT/account" --node "$URL" op identity "$(cat key.json)" --land
```

`git duck create <repo>` then makes a repository owned by that account and prints
its `duck://` link, and git clones, fetches and pushes over it. Its owner says
who else may push there.
