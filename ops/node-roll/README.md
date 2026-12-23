# Moving a network to a new core

A network's validators move it to a new core by vote, and every node and halo in it then moves by itself: validators, full nodes, halos on their own, and one that was switched off when it comes back. Nobody runs a command on any of those computers (the repo README, "A node and a halo run the core their own network adopted").

A node waits on no app. What waits is our own release: the app people run must read what the new core answers before the vote that brings it, so the order below is the publisher's, and a network that builds no apps of its own needs none of it.

1. Merge, then publish: a `stable` dispatch of core puts the new node and halo for each platform on the release channel.
2. If the new core changes anything an app reads or signs, the app that reads both the old and the new shape is published first, on every channel: desktop and TestFlight. A new shape goes on a new route or behind a capability (AGENTS.md), so most cores need no such release.
3. No program has to be Set first, on any network: neither a core nor a version it brings needs an app's update (`AGENTS.md`, Live contracts). A program that asks for what only the new core does is Set after it.
4. Update the network in the app's Updates page, as each validator's owner. Check brings each platform's node and halo from the release channel onto the network as blobs; Update votes for them (`CoreUpdate`). From the block that records it each node takes the file for its platform and goes on as it. By hand it is the same two steps: put the blobs (`/v1/core`, then `/v1/catalog/put`), wait until they are held, and vote, with the number valset's `Decisions` answers as the vote's `previous`. A vote still open when the network decides anything later about what its nodes run is void: put it up again if it is still wanted.
5. Read who runs what: valset's `Running` for the members' nodes and halo's `Running` for every listed halo. A row that still names the old build is a computer that is off, or that has no way to the network. A protocol version the core brings begins by itself after the last validator's node says it executes it; a validator that never will is removed by vote.

Nodes and halos tell what they run from `Version::Running` on. A network below it gets its first jump by an `Upgrade` vote, which nothing checks: cast it only where more than two thirds of the validators already run a core that executes the version, or the network stops at that height until they do.

A validator that moves is away for as long as its process takes to open again. The validators that already hold the file move at the same block, the one that records the vote, so the network makes no block until more than two thirds of them are back, however many it has.

A computer whose core does not work there goes back by hand: `follow_core = false` in its `node.toml` keeps it on the file it is started as (the repo README).
