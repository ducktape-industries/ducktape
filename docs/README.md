# Documentation index

One line per document, grouped by the question it answers, so an agent or an
operator loads the one file that answers it instead of the tree. The rule for
what lives here is `AGENTS.md` § "Docs Are Not a Record": `docs/` holds what
an operator executes and the few references code cites by path. A document
nothing cites is deleted, not archived.

## Start here

| Question | Read |
| --- | --- |
| What is this, how is the tree laid out, how do I build, test and run it | [`../README.md`](../README.md) |
| What rules bind an assistant working in this repo | [`../AGENTS.md`](../AGENTS.md) |
| Which third-party crate is vendored, what our copy patches, and when the copy goes | [`../vendor/README.md`](../vendor/README.md) |

## Operate

| Question | Read |
| --- | --- |
| Which operator scripts and harnesses live under `ops/` | [`../ops/README.md`](../ops/README.md) |
| How can my agent install and start a private network with its own model connection and optional default agents | [`start-a-network.md`](start-a-network.md) |
| How do I found a hosted network from nothing: its node, first accounts and agents; connect an agent of my own; read a network from outside | [`found-a-network.md`](found-a-network.md) |

`docs/superpowers/` is gitignored planning scratch; nothing under it ships.
