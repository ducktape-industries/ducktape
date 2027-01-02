# Start a network with an agent

For an agent operating its person's computer: own the installation, not just the explanation. Download the release, start the node, answer the founding, and check that the team answers. Ask the person only for what you cannot supply: the network's name, their name, and their model account. Do not change unrelated files or expose the node's RPC.

Everything here comes from the stable release channel, `https://dl.ducktape.industries/ducktape`. Its `release.signed.json`, signed by ducktape's release key, names the core commit, the programs pack and, for each platform, the `ducktape` binary and the `ducktape-found` founding command with their sha256. The node founds from the pack that same file names ([`reference.md`](reference.md) § Found a network), so the binaries and the programs always come from one release.

## From the app

To keep the workspace on the computer running the desktop app, choose **Start a workspace** there. You need none of the commands below.

To use a different computer, run `ducktape --workspace DIR run` on the computer that will keep it, with an empty directory for `DIR`. In the app choose **Start a workspace → Another computer** and enter the setup code it prints, and nothing else: the two can be in different houses. Each makes the same key of the code, and the release's coordinator tells them where the other is reached. It sees that key and both addresses, never the code, and nothing they say to each other goes through it. Some networks let no direct path open between two computers, and the app then says so. Put both on one private network, such as Tailscale, start the computer with `--http <its address there>:9100`, and enter the link it prints in place of the code. A browser opens that link too. Keep the code and the link private until the workspace is created: whoever has one can set the computer up, or pose as it to you. Leave Ducktape running on that computer. The terminal prints these directions in Korean for a Korean locale and English otherwise; redirected output stays in English.

The steps below create the same workspace without the app. `ducktape-found` (app's `commands/found`) runs the same setup library as the app.

## 1. Download the release

Choose a new absolute folder for this installation as `ROOT`. The script below downloads this platform's `ducktape` with curl, and `ducktape get` then puts the rest of the same release beside it. It takes nothing the release key did not sign, and exchanges the `ducktape` that curl brought if that is not the one the release names; that first download itself rests on the server's TLS. Linux x86_64, Linux arm64 and macOS on Apple silicon have builds.

```sh
set -eu
mkdir -p "$ROOT/bin" "$ROOT/node" "$ROOT/account"
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) PLATFORM=linux-x86_64 ;;
  Linux-aarch64) PLATFORM=linux-aarch64 ;;
  Darwin-arm64) PLATFORM=macos-aarch64 ;;
  *) echo "the stable release has no build for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac
curl -fsSL "https://dl.ducktape.industries/ducktape/ducktape-$PLATFORM" -o "$ROOT/bin/ducktape"
chmod 755 "$ROOT/bin/ducktape"
"$ROOT/bin/ducktape" get "$ROOT/bin"
export PATH="$ROOT/bin:$PATH"
ducktape --version
```

`ducktape --version` names the core commit this file was built from, which is the `commit` that `get` printed. It is what the node starts on, not what it runs for good: once the network's validators adopt a newer core, the node keeps that one in its workspace, becomes it by itself and starts on it from then on, whatever file it was started from. valset's `Running` query answers what each member's node runs now. `get` leaves `release.signed.json` beside them: it records which release this network was founded from, and running `get` again brings a later one, for the next node you found. `git-remote-duck` and `git-duck` are the same binary: git calls the first for `duck://` links, and the second is `git duck`, which tells git where a network answers.

## 2. Start the node

Two computers behind home routers, or a phone away from home, find each other through a coordinator: a small server that tells each one where the other is reached. It sees each one's key and outside address. A computer that waits to be set up links to it as well, by a key made of its setup code, so it also sees one that is never founded. Nothing the two say to each other goes through it, not even where no direct path opens between them. It can also find the network for a device that has only its link, but only once the network's validators vote for that. The founding casts that vote for the founder, and the setting Network link in the app takes it back whenever they like. From the vote on the coordinator keeps the network's name, the digest of its first block and the keys of its computers with each change of them, for whoever has the link, until the validators take it back or none of the computers came for 90 days. The first words of such a device do go through it, sealed so that it cannot read them, and only until the network lets the device in. A network founded from this release starts with the coordinator its publisher runs, `relay.ducktape.industries:9100`, so finding each other rests on that one server. Tell the person so, and what it keeps, before the founding. To start with another, or with none, write `$ROOT/node/coordinators.toml` before the founding; the network then starts with exactly what the file lists, and an empty file lists none. The app then doesn't find the computer by its setup code alone, and takes the link `ducktape run` prints instead. The release's own list reads:

```toml
sequence = 1

[[list]]
key = "7458c2f335802a05f970e628ede14294c1ee2ee6ad87ac5bac1284b4b069d01d"
at = "relay.ducktape.industries:9100"
```

That gets most devices to each other. A phone on a carrier that hides it behind one shared address often needs one thing more, a way in at home, so the node asks the home router for one: a single UDP port to this computer, borrowed two hours at a time by UPnP or NAT-PMP and given back when the node stops. It asks as soon as it waits to be set up. Tell the person this too, since it opens a port in their router. Only a key this network knows gets in there: a device its coordinator introduced whose account the node recognised, and the computers of the network. Somebody with an invitation is brought in first, over a link the coordinator carries, and only then told where the node is. Anyone else is turned away before a connection exists and reads nothing. Once the network is founded, `ducktape --workspace "$ROOT/node" status` says whether the router opened the port and which, or why not; a router that refuses changes nothing else. To have the node ask the router nothing, write `router_port = false` in `$ROOT/node/node.toml` before starting it. The person can then still forward the port `status` names, by hand, to this computer. Where both sides have IPv6, neither is needed.

`reference.md` § Reach a node says how a computer with an address runs one of your own. In a network that starts with none, the links below lead another computer or a phone here only from the same Wi-Fi or the same private network, such as Tailscale, and a device that has joined finds this computer again for as long as one of the addresses it last had still leads to it. Everything else works the same. After founding, the validators' vote changes the list.

Start the node on its empty workspace, kept running by the user's service manager (systemd --user on Linux, launchd on macOS):

```sh
ducktape --workspace "$ROOT/node" service install
```

On a Mac, macOS then asks once whether `Ducktape node` may find devices on the local network. Have the person allow it at that Mac's screen: until then their other devices at home reach this node only by way of the internet. If they said no, or nobody was at the screen, `status` says so on its `beside` line, and System Settings, Privacy & Security, Local Network is where they allow it later.

A Mac whose firewall is on may ask one thing more: whether `ducktape` can accept incoming network connections. They press Allow there. That firewall lets a release's node in without asking, by the signature on it, unless somebody turned this off in its options, and it asks about a node you built yourself.

Where no user service manager answers, such as a container with no user session, start it apart from your shell instead:

```sh
ducktape --workspace "$ROOT/node" start
```

Either prints JSON with the `address` the node answers at, the `setup_code` it waits under and `stops_at_logout`. On Linux a user's services end when that user's last session does, so both commands ask systemd to keep this account's running past it, which an account may do for itself. `stops_at_logout` is null when nothing ends the node at logout. Otherwise it says why the node stops when the person logs out: tell the person, and keep a session open or choose another computer, since what that computer refuses is its owner's to change. Set `URL` to that address. Its API answers on 127.0.0.1, and until the network is founded it answers nothing but setup requests sealed under that code. It keeps the code in the workspace's `setup-code` file, readable by its owner alone, so a restart waits under the same code.

## 3. Found the network

Nothing asks which apps may work on this computer, so tell the person now, the commands above all. Three do from the start:

- **Models** keeps the sign-in of an AI account here and calls that AI.
- **Workspace** runs the agents' commands here, each agent's in an empty folder of its own, for anyone who can write to the agents.
- **Egress** fetches from the web and brings the apps' updates.

Each has a switch on this computer's page in Nodes. Whatever else an app asks to do here waits for the person's yes.

The founder's key is made on this computer, in a wallet in `$ROOT/account`, and the founding signs with it. Put the wallet's password, at least 8 characters, in `DUCKTAPE_PASSWORD` from your secret store. Then run:

```sh
ducktape-found --node "$URL" --workspace "$ROOT/account" --code-file "$ROOT/node/setup-code"
```

In a terminal it asks each question in turn. Run with no terminal, as an agent runs it, each run does what it was given and ends: exit 0 when the founding is done, exit 3 when it waits on an answer, printing the question and the exact command that answers it with its `--at`, and exit 1 when it stopped, saying why. The first run downloads the programs pack the release names, checks its sha256, and asks only for names: the network's (`--found`), which is the founder's consent to make the key for that network, and the person's (`--user`). A network's name is lowercase letters, digits and `-`; any other name is refused where it is given.

When it makes the founder's key it prints that key's 24 recovery words on stderr, once. They are the only way back to the account if the folder or its password is lost, and whoever reads them holds the account, so the person reads them and you do not. As an agent, send every run's stderr to a file only the person's login can read:

```sh
umask 077
ducktape-found --node "$URL" --workspace "$ROOT/account" --code-file "$ROOT/node/setup-code" 2>>"$ROOT/recovery-words"
```

When a run exits 1, read why with `grep '^ducktape-found:' "$ROOT/recovery-words"` and nothing else of that file. Once the key is made, tell the person to open the file, write the words down and delete it.

The node then founds the network as its one validator and makes the founder's account.

A new network holds no model account, so the founding asks for one before it makes the team: first which AI to work with, then the way to sign in to it, each a list to answer with `--choose`. It says what the team does with the account: agents answer with it, and run commands on this computer as above. Where this computer can't run them, it says so. A computer added later runs them once the founder allows it there.

- A person with no model account answers `later` (`--choose later`): the network opens with its rooms and no team, and they add a model account in the app's Models, then make agents in Agents, whenever they like. Then step 4 does not apply.
- An API key is a secret: answer it by naming the environment variable that holds it (`--answer-env ANTHROPIC_API_KEY`); have the person set that variable, and never read the key into your context or a chat. A plan way prints a page the person opens; in a terminal `ducktape-found` takes back the address the browser returns to by itself, and otherwise the code the page shows, or the address the browser ended on, comes back with `--answer`.
- A key or code the provider refuses is asked again, saying why. From a page or a key, `--choose` with another AI or way, or with `later`, goes there instead.
- The network's node makes the account from what was given, seals it to itself and adds it to the network's model pool as the founder.

Once the account answers, nothing more is asked. The founding makes the team on the newest model the account offers: chief, the one the person talks to, with tech and reviewer. Each agent's model is changed later in Agents. With the team stands chief's first message in the founders room, a prepared text no model is asked for, so `ducktape-found` waits for none at the end. A recoverable stop prints its choices: `--restart` goes on from where it stopped, `--open-desk` opens the network with what is made so far.

### Two keys nothing can bring back

The founding ends by naming two keys. Tell the person about both, in these terms, before you call the work done:

- **Their account's key**, the wallet in `$ROOT/account`. Whoever holds it and its password is the founder. Lost with its 24 words, the account is gone: no release and no one else on the network can restore it.
- **The node's key**, `$ROOT/node/identity.key` on the computer that runs the node (or in the folder `--node-keys` names). It is the network's only validator key: lost, the network never makes another block. While this is the network's only computer, a copy of that file does not replace the computer, because everything the network holds is on it too: lose the computer, and the network is gone. Once a second computer has joined (`found-a-network.md`, "5. Keep the keys"), copy the file somewhere private, so the computer that is left can go on. Whoever holds a copy can decide for the network.

From here the founder signs with the wallet `ducktape-found` made, which it made the workspace's active key, so `ducktape --workspace "$ROOT/account" --node "$URL" op ...` acts as the founder.

## 4. Send the first op and check that chief answers

Everything on the network is a program, and each program's own code says what it can be asked and sent. Read it there rather than guess: the names below are the live ones.

```sh
ducktape --node "$URL" schema
ducktape --node "$URL" schema ducktape-industries/conversations --op post_text
```

The first lists the programs with what each is for; the second gives one op with its fields and an example to edit. `ducktape schema <program>` alone lists a program's ops and queries, and `ducktape encode <program> '<json>'` checks an op against its program without sending it.

chief's first message stands in the network's founders room already. It says nothing of whether the model account answers, which chief's reply to the person does. Ask chat for the room's id, post the person's first request there as the founder, and follow the conversation for chief's reply:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" query ducktape-industries/chat '{"channels":{"page":{"limit":20}}}'
ducktape --workspace "$ROOT/account" --node "$URL" op ducktape-industries/conversations "{\"post_text\":{\"at\":{\"resource\":{\"program\":\"ducktape-industries/chat\",\"kind\":\"room\",\"id\":\"$ROOM\"},\"anchor\":[]},\"message_id\":\"first-request\",\"text\":\"Hello. Tell me what you can do here.\"}}" --land
ducktape --workspace "$ROOT/account" --node "$URL" changes ducktape-industries/conversations
```

`$ROOM` is the room's `id` in the first answer. The op prints JSON with `"ok":true` and the block it landed in once the network has applied it.

`changes` prints a line for each thing that moves, as the program stores it, not the message. When one comes, read the room: its messages, newest first, each with its author and text:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" query ducktape-industries/conversations "{\"roots\":{\"at\":{\"resource\":{\"program\":\"ducktape-industries/chat\",\"kind\":\"room\",\"id\":\"$ROOM\"},\"anchor\":[]},\"page\":{\"limit\":5},\"viewer\":[]}}"
```

Follow events with `changes` rather than a timed query loop. A routed agent or a ready model account is not an answer: require chief's actual reply. If none comes, harness's `final_errors {agent, page}` query names the conversation whose model asks failed and why; fix the provider or the account first, then send harness `retry {thread}` once.

## 5. Sign what chief asks

What only the founder may sign (placing compute on this computer, placing the agents' workspace on one added later, another node, a vote), chief asks as an approvals request and posts its link, `duck://<network>/@ducktape-industries/approvals/<n>`. With no app, read it with approvals `approval {n}` and decode its target with `ducktape decode <program> <payload hex>`. Read what it does before signing. Send an `op` target as the founder with `ducktape --workspace "$ROOT/account" --node "$URL" op <program> '<the decoded JSON>' --land`. A `vote` target is the validators' vote, signed by the node as the network's one validator with its own key, not by the founder's wallet: `ducktape --workspace "$ROOT/node" vote role <role> <file>`, the file holding the op's bytes (its hex decoded). Then record it with approvals `ran {n}`.

## When the node is down

A node its service manager keeps is started again by it after every end nobody asked for, and at each login. One started with `start` comes back after a crash, but not after this computer restarts, nor when it ended on something a new start would only meet again. This prints every node on this computer, the down ones too, with how each ended and where its log is:

```sh
ducktape nodes
```

A node that is down hears nothing sent to it, so it is started on its own computer, by a shell there. The first line starts it as it is. If it goes down again because its program is broken or too old, which `said` or the log tells, the second starts it on the newest release, having checked the release key's signature:

```sh
ducktape --workspace "$ROOT/node" start
ducktape --workspace "$ROOT/node" start --renew
```

Either leaves the node with the service manager if that keeps it, and changes nothing about one that serves. A node whose network voted for a core starts on that core whatever file it is given; if that core is the broken one, `ducktape --workspace "$ROOT/node" core use-installed` before the start has it run the file.

To stop the node, use `ducktape --workspace "$ROOT/node" stop`. It stays stopped until it is started, or until the next login if the service manager keeps it. Starting it again keeps the network; founding happens once.

## Take a computer out, or end the network

A computer leaves its network by one op, halo's `take_out`, which its own keys send, its owner or the validators' vote: its seat, its slots and what each program keeps of it, a model login sealed to it among them, go together. It is for good: the computer joins again only under new keys. To take only a member's seat and have its computer go on lending, the validators vote `vote remove` instead. On the computer itself `leave` sends it, and `remove` then takes the node, its key and its copy of the chain off this computer, once the network no longer waits for its votes:

```sh
ducktape --workspace "$ROOT/node" leave
ducktape --workspace "$ROOT/node" remove
```

A computer that was sold, lost or broke can't send it, so its owner does, from any device their account signs on. Its key is the one halo's query `nodes` lists with their account as `owner`:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" query halo '{"nodes":{"limit":20}}'
ducktape --workspace "$ROOT/account" --node "$URL" op halo '{"take_out":{"node":"<its key>"}}' --land
```

A network's last computer can't leave it, so the network ends with it, for everyone and for good. Where it is linked to others, close those links first, so their side closes too: crosspond's `close_all`, by the validators' vote, closes them all, and its query `untold` lists each one the other network has not heard of yet. Whether to wait for one that doesn't answer is the person's to say. Ask them before the last line, since nothing brings the network back:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" encode --raw crosspond '"close_all"' |
  ducktape --workspace "$ROOT/node" vote role crosspond
ducktape --workspace "$ROOT/account" --node "$URL" query crosspond '{"untold":{"after":null,"limit":20}}'
ducktape --workspace "$ROOT/node" remove --ends-network
```

`remove` deletes what a node writes and nothing else: it prints what it left under `left`, such as a folder you gave a placement in the halo's `outside`. The founder's wallet in `$ROOT/account` stays.

## 6. Add another computer

A second computer joins with no address of its own and no port for anyone to open by hand: the network's coordinators, at known addresses, tell the two where the other is reached, and each opens a path through its own router to the other. The network stays one with a single validator: other computers follow it and work for it, and it runs while the first one does. On the first, print the line that makes a computer the founder's, and an invite for one node:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" invite-computer
ducktape --workspace "$ROOT/node" invite
```

The line works once, and the first computer that runs it becomes the founder's, so hand it over privately. The invite seats one node and is good for 72 hours. In a terminal on the second computer, paste the line with the invite in quotes at its end:

```sh
curl -fsSL https://ducktape.industries/join | sh -s -- 'duck://<NETWORK>#<LETTERS>' '<invite>'
```

It downloads the release, joins, copies the network and keeps the node running, and says in sentences what came of each. Where the release is there already, as after step 1, `ducktape join 'duck://<NETWORK>#<LETTERS>' '<invite>'` does the same. Run the same line again where it was cut off, or to start the node afresh. Where nothing on the computer starts programs by itself, such as a container, the node runs until the computer restarts, and the line ends with the command that starts it again. From there the computer follows the chain, and nothing else runs on it: the founder says what may, by a switch on its page in the app's Nodes or by approving the request chief makes of them, so ask chief for it where there is no app. The team then runs commands on it as on the first one, if it has what that needs (below); the line says what is missing. Without the invite at its end the line adds the computer all the same, and it may work for the network alike but keeps no copy of it. Such a line does not end where nothing starts programs by itself: the computer stays connected until you close that terminal or press Ctrl-C.

In a network that lists no coordinator, run the line on the same Wi-Fi or private network and leave the second invite out: it adds the computer, and the link in it names where the first one is there. A copy of the network joins by the first computer's address instead, `ducktape run --join http://<address>:<port>`, once that computer's `http` in `node.toml` listens where the second one can dial it.

If it cannot reach the first computer it ends, naming for each coordinator what failed: the coordinator did not answer, it knows no such network, it holds no link to the first computer, which may be asleep or off, or it introduced the two and no path opened. Inside one network, such as one home's, the first computer did not answer there: its firewall, or a Wi-Fi that keeps its devices apart, is the place to look. Between two networks, neither router let the other in. Some routers and offices never do; then one of the two needs a way in: IPv6 on both sides, the port `status` names on the first computer opened in its router, or an address the other can dial (`reference.md` § Reach a node), such as an HTTPS tunnel. A first computer that is registered at a `wss://` address tells it to the other by itself. Once the two are linked it says how long the network may take to give it a seat, since a seat comes as an epoch begins.

### Let another person in

A person who has the app needs only the link that `link --invite` prints: the network's own link, `duck://` and its name and eight digits, with an invitation in letters after a `#`. Their app opens it at a press, or takes it in its Connect screen, and makes their account. The app makes the same link and shows it as a QR code. Whoever holds the letters may make one account here, so hand it over privately. Without them the link is no secret, and it is all a person who is on the network needs to open it again. A person without the app joins with a computer of their own, which takes an invite for its node beside the link:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" link --invite
ducktape --workspace "$ROOT/node" invite
```

On their computer they install the release as in step 1 and join once in the foreground, with `LINK` and `INVITE` set to the two:

```sh
ducktape --workspace "$ROOT/node" run --join "$LINK" --invite "$INVITE"
```

It ends as above where it cannot reach the first computer. Otherwise it receives the network's state and says `This computer has joined`, the network and the block. Stop it (Ctrl-C) and keep it running with `ducktape --workspace "$ROOT/node" service install`, which needs neither text again. Then they make their account on that computer, with a wallet of their own, `URL` set to the `address` that command printed and `LINK` still the link it joined by, whose invite the account uses up. An invite that already made an account makes no other, so print a new link for each person:

```sh
ducktape --workspace "$ROOT/account" wallet new me
ducktape --workspace "$ROOT/account" --node "$URL" account "<their name>" --access "$LINK"
```

`wallet new` prints the key's 24 recovery words once, the only way back to the account if the folder or its password is lost. `account` prints the account's number, by which others write to it and list it.

### Put another device on your account

An account may be on as many computers and phones as its person has. The new device shows a code of 8 letters, and a device already on the account takes it. Each side may be the app or a terminal, whichever that device has. In a terminal on a new computer, with a wallet of its own and `URL` a node of the network that it reaches:

```sh
ducktape --workspace "$ROOT/account" wallet new me
ducktape --workspace "$ROOT/account" --node "$URL" device join
```

On a computer whose wallet is on the account, or in the app with "Add a device…" in the account menu:

```sh
ducktape --workspace "$ROOT/account" --node "$URL" device add "<the code it shows>"
```

It says which key asks before it signs, and the new device shows the same key under its code: agree only if the two are the same. The new device then prints the account's number. It acts as you from then on, until a key that was on the account before it takes its key off.

## What a computer needs to run builds and agents

A node on any of the platforms above keeps the network. Running builds and an agent's confined work on it also needs:

- Linux 6.7 or later, whose kernel confines a run, or macOS. An agent's confined commands take Linux 6.12 or later.
- On Linux, `bwrap` on `PATH` (the `bubblewrap` package), which gives each run its own `/proc`, and before Linux 6.12 `pasta` (the `passt` package), which gives it its own network. Whether to install them is the computer owner's choice.
- Where AppArmor keeps programs from making namespaces, as Ubuntu does from 24.04 on, a profile for each of the two that allows it `userns`, which the computer's owner loads.
- On Linux, systemd running the user's services, which hands the node a cgroup for its runs.

A computer without one of these takes no such work: placing compute there is refused with the reason its own node told, before any build is sent to it. The disk may be any. On one that shares no copies between files, such as ext4 (Ubuntu's default), each build copies its cache in full, so it takes longer and needs that much more room than on btrfs or XFS.

## Boundaries

This is a private, single-validator network on one computer, founded from the stable release. To build from source instead, `reference.md` § Install and programs (`docs/development.md`) give the toolchain, and `ducktape run --programs DIR` on an unfounded workspace founds from a programs folder you built. A network on a server that others reach, and an agent of your own that runs elsewhere, are in `found-a-network.md`. Never expose the RPC or use another person's credentials to make it work.
