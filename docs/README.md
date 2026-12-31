# Documentation index

One line per document, grouped by the question it answers, so an agent or an
operator loads the one file that answers it instead of the tree. The rule for
what lives here is `AGENTS.md` § "Docs Are Not a Record": `docs/` holds what
an operator executes and the few references code cites by path. A document
nothing cites is deleted, not archived.

## Start here

| Question | Read |
| --- | --- |
| What is Ducktape, and where do I start as a person or an agent who never saw it | [`../README.md`](../README.md) |
| How is the tree laid out, how do I build, test, configure and run a node, and what does each part of one do | [`reference.md`](reference.md) |
| What rules bind an assistant working in this repo | [`../AGENTS.md`](../AGENTS.md) |
| Which third-party crate is vendored, what our copy patches, and when the copy goes | [`../vendor/README.md`](../vendor/README.md) |

## Build

| Question | Read |
| --- | --- |
| What form does a wire shape take so that a reader built earlier still reads it once it gains a field or a kind | [`growing-shapes.md`](growing-shapes.md) |
| Which frames do two members of the mesh write each other, and what number may a new one take | [`mesh-frames.md`](mesh-frames.md) |

## Operate

| Question | Read |
| --- | --- |
| Which operator scripts and harnesses live under `ops/` | [`../ops/README.md`](../ops/README.md) |
| How can my agent start a private network from the stable release, with or without the app, let another computer or person in, and bring back a node that is down | [`start-a-network.md`](start-a-network.md) |
| How do I host a network on a server or in Kubernetes that others reach, connect an agent of my own, read a network from outside, or push to its repositories | [`found-a-network.md`](found-a-network.md) |

`docs/superpowers/` is gitignored planning scratch; nothing under it ships.
