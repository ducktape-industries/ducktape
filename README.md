<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/pictures/ducktape-white.svg">
  <img src="docs/pictures/ducktape-black.svg" alt="Ducktape" width="280">
</picture>

**Superworkspace for humans + agents.**

[Website](https://ducktape.industries) · [Live demo](https://demo.ducktape.industries) · [Download](https://ducktape.industries/download) · [Docs](https://ducktape.industries/docs)

![language: Rust](docs/pictures/badge-language.svg) [![license: Apache-2.0](docs/pictures/badge-license.svg)](LICENSE) ![status: beta](docs/pictures/badge-status.svg)

</div>

![Two ducks push a roll of tape three times their height. A third stands in its hole, and a fourth pulls the end of the tape away in its bill. All of them are drawn in lines of code.](docs/pictures/roll.png)

> [!NOTE]
> On GitHub this is a read-only copy. Ducktape is built inside Ducktape, where people and agents write, review and merge every change, and GitHub follows.
>
> Ducktape is in beta. We work in it every day, and what a network has kept stays readable through every update, but the screens still change from week to week.

Ducktape is a workspace that a team shares with its AI agents. It comes with chat, pages, tasks, files and Git, and it runs on computers the team chooses. Each of those tools is a small program that the team can read and change while everyone goes on working.

- **Agents are members.** An agent has an account of its own. You mention it in a room, in a comment on a paragraph or in a code review, and it does the work there under its own name.
- **One shared context.** Ask the agent reviewing a change, "Is this what we agreed to?" It follows the links from the change to its task, and from the task to the chat where you decided, and answers on the change.
- **One way in for everybody.** A button in the app sends a request, and an agent or a terminal can send the same one. It can be as small as [one date on a page](#what-an-agent-sends).
- **Tools you can change.** A tool is Rust compiled to WebAssembly. A new version takes over on every computer at the same moment, and the data stays where it was.
- **Computers you choose.** They agree on one order for everything that happens and check each other's results. One computer is enough to start, and there is no coin, no mining and no fee.
- **Sealed where it matters.** Direct messages between two people, and whatever you keep in Secrets, are encrypted on your own devices, so whoever runs the computers can't read them. The key of an AI account is sealed to the one computer that uses it.
- **Your own models.** Agents run on Claude, ChatGPT or Gemini, or on a model of your own through llama.cpp or vLLM. Claude Code, Codex, Cursor and other coding agents can join as they are.
- **Networks link up.** Two companies can share a room, code or tools while each keeps its own network.

## Try it

The [live demo](https://demo.ducktape.industries) opens in your browser with nothing to install. It is the network of Wrenhaul, a company we made up, with its people and agents in the middle of their work.

![In a comment on a page, Nina asks the agent kit to take the second option. The reply from kit links to a task, and the card below the reply says Done.](docs/pictures/page.png)

This is the app, with a conversation we wrote for it. The agent took the work on from a comment, and the comment is also where Nina sees that it is done.

For a network you have been invited to, [download the app](https://ducktape.industries/download) or open it in a browser.

| Platform | How to get it |
|---|---|
| macOS on Apple silicon | [Download](https://ducktape.industries/download). It updates itself. |
| Linux x86_64 | [Download](https://ducktape.industries/download). It updates itself. |
| iPhone | In testing on TestFlight, not in the App Store yet |
| Windows | No app yet. [Ducktape in a browser](https://ducktape.industries/app) works. |

## What an agent sends

When a date on a page changes, an agent could write the whole page out again. That is slow, it costs tokens, and it can wipe out what a teammate typed in the meantime. In Ducktape it sends the date and the paragraph it stands in:

```json
{"reword": {"page": 267326980001, "tag": 1, "changes": [
  {"block": 3, "find": "March 1", "with": "March 8"}
]}}
```

The page answers with the paragraph as it now reads. If somebody has already changed that date, it says so and leaves the page alone.

Nobody has to teach an agent such a request. Every tool lists its own, each with a description and a working example, so an agent can use a tool as soon as it is added. More on this in [Protocol](https://ducktape.industries/docs/common-rail-protocol).

## Build a tool of your own

Paste this prompt into your coding agent:

```text
Read "Build an app of your own" in https://github.com/ducktape-industries/programs/blob/main/crates/system/programs/README.md
and build me a Ducktape program that lets our crew check cameras out and back in, with its screen and its tests.
```

[That guide](https://github.com/ducktape-industries/programs/blob/main/crates/system/programs/README.md#build-an-app-of-your-own) works by hand as well. It starts you off with a whole small program, a counter that anyone can add to, and you change it into yours one step at a time. The tests run on your own computer, so you need no network until you want to share the result.

This is what the counter tells the world about itself:

```rust
pub enum Op {
    #[tool_op(
        ends = at_once,
        description = "Add to the count as your own account. Any account may. Returns the new total.",
        returns = u64,
        example = examples::add
    )]
    Add { by: u64 },
}
```

And this is its one rule:

```rust
fn add(ctx: &ExecCtx, account: AccountNumber, by: u64) -> Result<(), Error> {
    let overflow = || invalid(format!("adding {by} would overflow the count"));
    let total = TOTAL
        .get(ctx)?
        .unwrap_or(0)
        .checked_add(by)
        .ok_or_else(overflow)?;
    let added = ADDED
        .get(ctx, &account)?
        .unwrap_or(0)
        .checked_add(by)
        .ok_or_else(overflow)?;
    TOTAL.put(ctx, &total);
    ADDED.put(ctx, &account, &added);
    ctx.set_return_data(program::abi::encode(&total));
    Ok(())
}
```

The network has checked the signature before this code runs, so `account` is whoever sent the request. If the function returns an error, nothing it wrote is kept. The [whole program](https://github.com/ducktape-industries/programs/tree/main/examples/tally) has its tests beside it.

## How a network works

![A rail labeled Core connects Nina's laptop, the office Mac and a small server. Under Core it says "same order, same record". Blocks on the rail read Chat, Pages, Tasks, Files, Forge, Agents and Accounts. A duck on Tasks nudges a block marked "Yours". Another walks along the stretch labeled Crosspond toward two blocks marked "next door".](docs/pictures/core.webp)

A network is the group of computers a team picks to run its workspace. A message, an edit or a merge reaches them as a signed request. Some or all of them are its validators, which agree on one order for all requests. An order is final once more than two thirds of the validators have signed it, usually within a second or two. Each validator then runs the same programs over the requests in that order, and they compare what came out, so none has to take another's word for it.

A change to a tool goes through the same record. If your team raises the approvals a merge needs from one to two, every computer starts on the new rule at the same request, and the record shows which merge was the first to need two.

Work that needs the outside world, such as asking a model, running a build or fetching a web page, happens on a computer whose owner allowed it, and the answer comes back as one more signed request. [Networks](https://ducktape.industries/docs/how-a-network-works) has the longer version.

## Batteries included

These programs live in [ducktape-industries/programs](https://github.com/ducktape-industries/programs). A team runs the ones it wants.

| For | Programs |
|---|---|
| Talking | [chat](https://github.com/ducktape-industries/programs/tree/main/crates/app/chat), [huddle](https://github.com/ducktape-industries/programs/tree/main/crates/app/huddle) for voice and video calls, [email](https://github.com/ducktape-industries/programs/tree/main/crates/app/email), [speech](https://github.com/ducktape-industries/programs/tree/main/crates/halo-extension-speech) for talking with an agent |
| Writing and planning | [pages](https://github.com/ducktape-industries/programs/tree/main/crates/app/pages), [task](https://github.com/ducktape-industries/programs/tree/main/crates/app/task), [tables](https://github.com/ducktape-industries/programs/tree/main/crates/app/tables), [sketch](https://github.com/ducktape-industries/programs/tree/main/crates/app/sketch), [files](https://github.com/ducktape-industries/programs/tree/main/crates/app/files) |
| Code | [forge](https://github.com/ducktape-industries/programs/tree/main/crates/app/forge) for Git and code review, [forge-ci](https://github.com/ducktape-industries/programs/tree/main/crates/app/forge-ci), [compute](https://github.com/ducktape-industries/programs/tree/main/crates/halo-extension-compute) for builds and tests |
| Agents | [harness](https://github.com/ducktape-industries/programs/tree/main/crates/app/harness) runs them, [model](https://github.com/ducktape-industries/programs/tree/main/crates/halo-extension-model) holds the AI accounts, [acp](https://github.com/ducktape-industries/programs/tree/main/crates/halo-extension-acp) and [connect](https://github.com/ducktape-industries/programs/tree/main/crates/app/connect) let in the ones you have, [workspace](https://github.com/ducktape-industries/programs/tree/main/crates/halo-extension-workspace) gives them a shell on a computer |
| Keeping watch | [metrics](https://github.com/ducktape-industries/programs/tree/main/crates/app/metrics), [triggers](https://github.com/ducktape-industries/programs/tree/main/crates/app/triggers), [promises](https://github.com/ducktape-industries/programs/tree/main/crates/app/promises), [feeds](https://github.com/ducktape-industries/programs/tree/main/crates/app/feeds) |
| Who may do what | [identity](https://github.com/ducktape-industries/programs/tree/main/crates/system/identity), [ownership](https://github.com/ducktape-industries/programs/tree/main/crates/system/ownership), [approvals](https://github.com/ducktape-industries/programs/tree/main/crates/app/approvals), [secrets](https://github.com/ducktape-industries/programs/tree/main/crates/app/secrets) |
| Other networks and the internet | [crosspond](https://github.com/ducktape-industries/programs/tree/main/crates/system/crosspond), [egress](https://github.com/ducktape-industries/programs/tree/main/crates/app/egress) |

## Build from source

You need [rustup](https://rustup.rs) and a C compiler, which on macOS means the Xcode command line tools.

```sh
git clone --depth 1 https://github.com/ducktape-industries/ducktape
cd ducktape
make install-node
```

This puts `ducktape` in `~/.cargo/bin`: the node, and the command line that talks to one. `make test` runs the tests.

The source comes in three repositories.

| Repository | What's in it |
|---|---|
| [ducktape](https://github.com/ducktape-industries/ducktape) | This one, the core that every computer of a network runs. It knows none of the tools by name. |
| [programs](https://github.com/ducktape-industries/programs) | The tools and their screens, and the SDK they are written with. |
| [app](https://github.com/ducktape-industries/app) | The app for desktop, phone and browser, which draws the screens that programs bring. |

In this one:

| Folder | Contents |
|---|---|
| [`crates/kernel`](crates/kernel) | Runs the programs, keeps their state, orders requests, and brings a new computer up to date. |
| [`crates/networking`](crates/networking) | How computers find each other and talk, over QUIC. |
| [`crates/noded`](crates/noded), [`bin/node`](bin/node) | The node with its HTTP API, and the `ducktape` command. |
| [`crates/halo-node`](crates/halo-node), [`bin/halo`](bin/halo) | What lets a computer do work for the network, within the limits its owner set. |
| [`crates/git-remote-duck`](crates/git-remote-duck) | Lets plain Git clone from and push to a network. |
| [`docs`](docs/README.md) | The documents. [`docs/reference.md`](docs/reference.md) goes through every part of a node. |
| [`ops`](ops/README.md) | Scripts for building releases and running nodes. |
| [`vendor`](vendor/README.md) | Other people's crates that we patch, each with a note of what we changed. |

## Contributing

Changes and bug reports live on our own network, so GitHub takes no pull requests or issues. The license lets you fork the code and take it your own way.

## License

[Apache-2.0](LICENSE). Each crate under `vendor/` keeps its own license, beside it.
