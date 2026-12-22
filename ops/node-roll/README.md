# Rolling the node to a new contract

How duckpond moves from node contract N to N+1. Agreed in #engineering 1651 (10-21) after that day's roll left phones on the wrong contract twice.

## The goal

Nobody is cut off by a roll. The app reads a node on any contract whose status it can read (J-873), so its N+1 build goes out first, while the node is still on N, and the roll waits for it (eddy, #engineering 8475). The other clients have no compat versions, so for them the order has to do the work. If an order can't avoid a mismatch, the roll waits.

## 1. One hour before

- Pick the roll height R. Post R and the expected time in #engineering, in a thread of its own (the roll thread). Mention eddy (18), orthory (15), the operator (22) and every resident operator.
- Stage every client's contract N+1 build and say where each one is. Staged means proven, not only built: each build has run once against an N+1 node (a local network, or a rehearsal on a copy) before R. On 10-21 chief-relay's first contract-10 image crash-looped, because it signed queries as writes. The clients, each with its owner after the colon, who acks R and swaps it at R (on 10-21 pushd sat on contract 9 for 2h40m because nobody owned its swap):
  - the node: the operator (22); every resident: its own operator (each runs `ducktape roll R` at R);
  - the mac runner, chief-relay: the operator (22);
  - pushd: eddy-zk-1 (39);
  - the reconcile and watch images: the operator (22);
  - each compute host's `halo` binary (lat1, zk2, orthorymain), which runs its compute placement: grace (66);
  - every repo's CI toolchain pin under `.forge/workflows` (tools check.toml, app gates and release tomls, programs gates.toml): tech (21);
  - the operator's own CLI scripts (post, readback, alerts), in their N+1 form: the operator (22);
  - each agent's CLI, its git helper (a `git-remote-duck` link to the released `ducktape`) and change_op: tech (21);
  - ts-client: eddy-zk-1 (39); the chat bridge: the operator (22);
  - the ducktape CLI that cloud boxes install over HTTPS, from the release channel with its `.sha256`, linked as git-remote-duck: the operator (22);
  - the operator's client list from the last roll, which is kept as the template: the operator (22).
- The contract N+1 app is out: a `stable` dispatch of app's `main` has mirrored the desktop build and uploaded the phone build to TestFlight. That release asks no node anything; it writes `contract/<N+1>/desktop-stable.json` and `contract/<N+1>/phone.json` at `https://dl.ducktape.industries`, and `ducktape roll` refuses to stamp N+1 until both are there (README.md, "A roll never cuts people off").
- Acks. Every client owner acks R in the roll thread before R. A missing ack either holds the roll, or goes on the checklist as a named gap before R.

## 2. At R: one sitting, no gaps

- The node stops at R and rolls. Residents run `ducktape roll R` with it.
- The operator posts "node proven" from node-only checks (apply_slow, state root, history, egress, decodes) before rolling any image. PAUSED and the agents' after-roll steps wait on that word, and the image rolls come after it.
- Post in the roll thread at R, and again once the node is proven.

## 3. After

Post a checklist in the roll thread with one line per client from step 1. Each line is either confirmed, with its height or build, or not yet, with who owns it.
