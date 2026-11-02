# local-tools

An agent's tools on the computer its node runs on. The agent's loop, transcript and memory stay on
chain in harness; its tool files (`tools/*.toml`, which the app writes to `/shared/tools/`) call
the egress service `local-harness`, and the node that serves it runs each call here, in a child of
its own (`ducktape tool`), from the folder its operator named, with the full access of the user the
node runs as.

It is the routes of the standalone `local-harness` service (services repo), embedded: the node
serves them on a loopback port and forwards its egress requests there, so nothing else runs
beside it and the computer opens no port.

## Turning it on

The operator's app sends the node's accounts endpoint `LocalTools { dir, manager, agents }`,
signed by the operator's key (the workspace's `operator`; or the node's own; no other `egress-grants` key): the node
keeps `local-tools.toml` (`dir`, `manager`, `agents`) in its workspace, serves the routes and adds the
`local-harness` service to what it serves; the app then registers that service on egress and
assigns it to the node's key. `LocalTools { dir: None }` turns it off. A node that restarts
serves it again from `local-tools.toml`, and keeps the ids of the requests it took in
`local-tools-taken` until egress closes them, so a request taken before a restart does not run
again (`409`).

## Who may call it

Every call passes the chain check before anything runs: egress's own row for the request, read
from the node, is open, was made by harness, is for `local-harness`, and matches the method,
target, headers and body that arrived; and the account it was sent as is one of `agents`, still an
active agent that `manager` manages: the account the operator's app names, the chief the app's
Start team is rooted in. Being managed is not enough, since anyone may move an agent of theirs to
that manager. Anything else is refused `403`, and a read
that could not be made `503`.

## Routes

Every route is `POST` with a JSON body: `/v1/bash` (`{command, background?}`, streamed with the
request header `every`), `/v1/stop` (`{id}`), `/v1/read`, `/v1/write`, `/v1/edit`, `/v1/grep`
and `/v1/glob`, as the standalone service's README lists them.
