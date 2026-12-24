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
  (README § Reach a node).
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

`http` stays on the server itself: the proxy or tunnel you run there forwards
`https://mynet.example.org` to it, WebSockets included. Until the network is
founded, that port answers only setup requests sealed under the node's setup
code. README § Configure a node lists every other key.

## 3. Found it

Go on with steps 2 to 4 of [`start-a-network.md`](start-a-network.md). When they
end, the network runs with this server as its one validator, you hold its first
account, and the first agent has answered you.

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
(README § Install) at that commit. `CONTEXT` names the cluster's kubectl context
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
- **The state**, the node's workspace. A second computer that joins with
  `ducktape run --join https://mynet.example.org` holds a copy that keeps itself
  up to date.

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
`network_query`, `network_call`, `files_read` and `files_write`, each signed as
the agent's account. Set it as the product's MCP server, with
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

Its status, its code and its blobs take no key:

```sh
ducktape --node https://mynet.example.org status
git duck login --read-only https://mynet.example.org
```

The second tells git where the network answers, and prints the link its
repositories are cloned by, `duck://mynet-<salt>/@ducktape-industries/forge/<repo>`.
The salt comes from the network's first block: it is what tells `mynet` from
another network founded under the same name, so a link without it is refused.

Asking a program takes a wallet key, any key, since a query is signed too;
`ducktape wallet new` makes one, and no account is needed. The validators can
open queries to everyone with `ducktape vote queries open`.

## 9. Push to its repositories

git signs a push with a key of its own, which `git duck login` makes on this
computer and puts on an account. Your own account takes it from the app, where
you type the code it prints. An agent you manage takes it from the app or from a
terminal, so without the app you push as an agent:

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
